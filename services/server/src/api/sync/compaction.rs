//! Snapshot compaction: supersession graph and compacted record generations.

use super::*;

/// True when every non-revoked device of the vault has declared that it fences
/// snapshot pages by compaction generation. New pairings start undeclared, so
/// physical compaction pauses until they declare (fail closed).
pub(in crate::api) const ROSTER_FENCED: &str = "SELECT NOT EXISTS (SELECT 1 FROM devices WHERE vault_id=$1 AND revoked_at IS NULL AND NOT compaction_generation_fence)";

/// Idempotently records that `device` fences snapshot pages by generation.
pub(in crate::api) async fn declare_compaction_fence(
    db: &PgPool,
    vault: Uuid,
    device: Uuid,
) -> Result<(), sqlx::Error> {
    let mut tx = crate::scope::begin(db, vault).await?;
    sqlx::query("UPDATE devices SET compaction_generation_fence=TRUE WHERE vault_id=$1 AND device_id=$2 AND revoked_at IS NULL AND NOT compaction_generation_fence")
        .bind(vault)
        .bind(device)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Minimum spacing between physical passes for one vault. Each pass that
/// deletes rows bumps the generation and restarts in-flight snapshot imports,
/// so slow (background-only) clients need long stable windows.
pub(super) const COMPACTION_INTERVAL: &str = "24 hours";

/// Terminal records (removals/tombstones) stay retained this long after
/// arrival even when superseded, so offline readers still observe them.
pub(super) const TERMINAL_RETENTION: &str = "90 days";

/// Supersession rows examined per vault pass; larger graphs finish on later passes.
pub(super) const COMPACTION_EDGE_LIMIT: i64 = 250_000;

/// Records removed per vault pass. Matches the 100k snapshot ceiling, so one
/// pass can retire a whole snapshot's worth of superseded state.
pub(super) const COMPACTION_BATCH_ROWS: usize = 100_000;

/// Expired unsuperseded terminal roots considered per vault pass.
pub(super) const COMPACTION_ROOT_LIMIT: i64 = 100_000;

/// A saturated pass (batch, edge or root limit reached) is retried after this
/// much stable time instead of a full `COMPACTION_INTERVAL`, so a busy vault
/// drains its backlog while snapshot imports still get hour-long windows.
pub(super) const COMPACTION_BACKLOG_RETRY: &str = "1 hour";

/// Supersession edges the expired-root ancestry walks may follow per pass, summed
/// over all roots: four edge pages. One root's walk follows each edge at most
/// once, so only roots whose ancestries overlap can reach this bound.
pub(super) const MAX_ANCESTRY_EDGES: usize = 4 * COMPACTION_EDGE_LIMIT as usize;

/// Retained records sharing a root's grouping key, read for the expiry guard.
pub(super) const COMPACTION_SAME_KEY_LIMIT: i64 = 1_024;

/// A replay-pruned terminal record at least `TERMINAL_RETENTION` old.
pub(super) struct ExpiredRoot {
    pub(super) cursor: i64,
    /// Other retained records with the same grouping key (bounded).
    pub(super) same_key: Vec<i64>,
    /// The bound was reached, so survivors may be unknown.
    pub(super) same_key_truncated: bool,
}

/// One supersession row: `replacement` (by cursor) names a target identity.
pub(super) struct Edge {
    pub(super) replacement: i64,
    pub(super) target: Target,
}

pub(super) enum Target {
    /// A retained record that this reference may legitimately remove.
    Valid { cursor: i64, deletable: bool },
    /// A retained record this reference may not remove (command, foreign
    /// legacy row or self reference). It neither authorizes nor blocks.
    Protected,
    /// Already compacted, or a retained pin that this edge cannot remove.
    Resolved,
    /// Not uploaded yet. Its replacement must stay until it arrives, or the
    /// late arrival would have nothing superseding it.
    Pending,
}

/// Chooses records to delete from one vault's supersession graph.
///
/// A target is removed only when (a) it is replay-pruned and not a young
/// terminal, its own rows are complete, and no pending reference holds it;
/// (b) a valid supersession path from it reaches a record that no valid
/// supersession targets (a retained representative), at any distance; and
/// (c) every valid target it supersedes is itself removed in the same pass, so
/// no ancestor is stranded without its superseder. Rule (c) keeps the greatest
/// set closed under supersession. Cycles have no representative and remain.
///
/// There is no depth limit. Rules (a) and (b) take one reverse walk from the
/// representatives, rule (c) a worklist, and root safety one forward
/// propagation. Each follows every supersession reference at most a constant
/// number of times; the chosen set is ordered, so rule (c) is O((V + E) log V)
/// with V records and E references.
///
/// `expired_roots` are replay-pruned terminal records at least
/// `TERMINAL_RETENTION` old. One that no valid reference targets expires
/// together with its whole ancestry, but only when every reference in that
/// ancestry is valid-and-deletable or already resolved: a pending, protected
/// or not-yet-deletable ancestor keeps the whole root. As defence in depth, a
/// retained record with the same grouping key outside that ancestry also keeps
/// the root (the key is a hint for this guard, never deletion authority).
/// Non-terminal roots (the latest state) never expire.
///
/// Ancestries are collected with a visited set, and ancestries of different
/// roots can overlap. Together the walks of one pass follow at most
/// `MAX_ANCESTRY_EDGES` supersession edges. When that bound is reached, the
/// root being walked and every later root are kept for this pass, so an
/// incomplete walk never expires anything.
pub(super) fn select_compaction(
    edges: &[Edge],
    expired_roots: &[ExpiredRoot],
    incomplete_from: Option<i64>,
    batch: usize,
) -> (Vec<i64>, bool) {
    select_compaction_within(
        edges,
        expired_roots,
        incomplete_from,
        batch,
        MAX_ANCESTRY_EDGES,
    )
}

/// `select_compaction` with an explicit ancestry bound; tests use small bounds.
/// Also reports whether the closed set exceeded `batch` before truncation: the
/// second `close()` after `take(batch)` can shrink the kept set below `batch`
/// when an in-set record superseded a target beyond the cut, so callers must
/// use the flag rather than `cursors.len() == batch` to detect a saturated pass.
pub(super) fn select_compaction_within(
    edges: &[Edge],
    expired_roots: &[ExpiredRoot],
    incomplete_from: Option<i64>,
    batch: usize,
    ancestry_edges: usize,
) -> (Vec<i64>, bool) {
    let graph = SupersessionGraph::new(edges);
    // A node whose own outgoing rows may be truncated is never removed.
    let complete = |cursor: i64| incomplete_from.is_none_or(|cut| cursor < cut);
    let reaching = graph.reaching_representative();
    let mut chosen: BTreeSet<i64> = graph
        .deletable
        .iter()
        .filter(|&(&cursor, &ok)| {
            ok && complete(cursor) && !graph.held.contains(&cursor) && reaching.contains(&cursor)
        })
        .map(|(&cursor, _)| cursor)
        .collect();
    chosen.extend(graph.expired_ancestries(expired_roots, &complete, ancestry_edges));
    graph.close(&mut chosen);
    let batch_limited = chosen.len() > batch;
    if batch_limited {
        chosen = chosen.into_iter().take(batch).collect();
        graph.close(&mut chosen);
    }
    (chosen.into_iter().collect(), batch_limited)
}

/// One pass's supersession edges, indexed in both directions.
#[derive(Default)]
pub(super) struct SupersessionGraph {
    /// Valid target -> replacements that supersede it.
    successors: HashMap<i64, Vec<i64>>,
    /// Replacement -> valid targets it supersedes.
    supersedes: HashMap<i64, Vec<i64>>,
    /// Valid target -> whether it may be removed (replay-pruned, not a young terminal).
    deletable: HashMap<i64, bool>,
    /// Replacements whose own pending reference holds them.
    held: HashSet<i64>,
    /// Replacements with a pending or protected reference; their roots never expire.
    unresolved: HashSet<i64>,
}

impl SupersessionGraph {
    fn new(edges: &[Edge]) -> Self {
        let mut graph = Self::default();
        for edge in edges {
            match edge.target {
                Target::Valid {
                    cursor,
                    deletable: ok,
                } => {
                    graph
                        .successors
                        .entry(cursor)
                        .or_default()
                        .push(edge.replacement);
                    graph
                        .supersedes
                        .entry(edge.replacement)
                        .or_default()
                        .push(cursor);
                    graph.deletable.insert(cursor, ok);
                }
                Target::Pending => {
                    graph.held.insert(edge.replacement);
                    graph.unresolved.insert(edge.replacement);
                }
                Target::Protected => {
                    graph.unresolved.insert(edge.replacement);
                }
                Target::Resolved => {}
            }
        }
        graph
    }

    /// Targets with a valid supersession path to a retained representative: a
    /// reverse walk from the representatives, O(V + E).
    fn reaching_representative(&self) -> HashSet<i64> {
        let mut reaching = HashSet::new();
        let mut stack: Vec<i64> = self
            .supersedes
            .keys()
            .copied()
            .filter(|record| !self.successors.contains_key(record))
            .collect();
        while let Some(record) = stack.pop() {
            for &target in self.supersedes.get(&record).into_iter().flatten() {
                if reaching.insert(target) {
                    stack.push(target);
                }
            }
        }
        reaching
    }

    /// Records with an ancestor that cannot expire (not deletable, incomplete or
    /// unresolved): one forward propagation along successors, O(V + E).
    fn tainted(&self, complete: &impl Fn(i64) -> bool) -> HashSet<i64> {
        let mut tainted = HashSet::new();
        let mut stack: Vec<i64> = self
            .deletable
            .keys()
            .copied()
            .filter(|&target| {
                !(self.deletable[&target] && complete(target) && !self.unresolved.contains(&target))
            })
            .collect();
        while let Some(record) = stack.pop() {
            for &replacement in self.successors.get(&record).into_iter().flatten() {
                if tainted.insert(replacement) {
                    stack.push(replacement);
                }
            }
        }
        tainted
    }

    /// `root` and every record with a supersession path to it. `None` when the
    /// walk would follow more than `budget` supersession edges in total.
    fn ancestry(&self, root: i64, followed: &mut usize, budget: usize) -> Option<HashSet<i64>> {
        let mut seen = HashSet::from([root]);
        let mut stack = vec![root];
        while let Some(record) = stack.pop() {
            for &target in self.supersedes.get(&record).into_iter().flatten() {
                *followed += 1;
                if *followed > budget {
                    return None;
                }
                if seen.insert(target) {
                    stack.push(target);
                }
            }
        }
        Some(seen)
    }

    /// Ancestries of the expired roots that may expire, in the given order.
    /// Stops at the first walk that exceeds the budget: that root and the rest are kept.
    fn expired_ancestries(
        &self,
        roots: &[ExpiredRoot],
        complete: &impl Fn(i64) -> bool,
        budget: usize,
    ) -> Vec<i64> {
        let tainted = self.tainted(complete);
        let mut followed = 0;
        let mut expired = Vec::new();
        for root in roots {
            let cursor = root.cursor;
            if root.same_key_truncated
                || self.successors.contains_key(&cursor)
                || !complete(cursor)
                || self.unresolved.contains(&cursor)
                || tainted.contains(&cursor)
            {
                continue;
            }
            let Some(ancestry) = self.ancestry(cursor, &mut followed, budget) else {
                break;
            };
            if root.same_key.iter().all(|key| ancestry.contains(key)) {
                expired.extend(ancestry);
            }
        }
        expired
    }

    /// Rule (c) as a greatest fixed point: drops each chosen record that
    /// supersedes a valid target outside the set, then whatever that strands.
    /// A dropped record re-examines only the chosen records that supersede it.
    fn close(&self, chosen: &mut BTreeSet<i64>) {
        let mut work: Vec<i64> = chosen
            .iter()
            .copied()
            .filter(|&record| {
                self.supersedes
                    .get(&record)
                    .into_iter()
                    .flatten()
                    .any(|target| !chosen.contains(target))
            })
            .collect();
        while let Some(record) = work.pop() {
            if !chosen.remove(&record) {
                continue;
            }
            for &replacement in self.successors.get(&record).into_iter().flatten() {
                if chosen.contains(&replacement) {
                    work.push(replacement);
                }
            }
        }
    }
}

/// Physically removes superseded, replay-pruned records (see
/// `select_compaction`). Each vault is processed at most once per
/// `COMPACTION_INTERVAL`, least recently processed first, and only while its
/// whole device roster fences snapshot pages. Before deletion, each record's
/// retry identity is copied to `compacted_records`, which ingest consults so a
/// late retry stays a duplicate and a reused sequence stays a conflict.
pub async fn compact_records(db: &PgPool) -> Result<u64, sqlx::Error> {
    let vaults: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT v.vault_id FROM vaults v WHERE v.replay_floor_cursor > 0 AND (v.last_compacted_at IS NULL OR v.last_compacted_at <= now()-interval '{COMPACTION_INTERVAL}') AND NOT EXISTS (SELECT 1 FROM devices d WHERE d.vault_id=v.vault_id AND d.revoked_at IS NULL AND NOT d.compaction_generation_fence) ORDER BY v.last_compacted_at NULLS FIRST, v.vault_id LIMIT $1")))
        .bind(PRUNE_BATCH_VAULTS).fetch_all(db).await?;
    let mut removed = 0;
    for vault in vaults {
        match compact_vault(db, vault).await {
            Ok(count) => removed += count,
            Err(error) => {
                // One vault's failure must not starve the others: its transaction rolled
                // back, so back it off for a full interval and continue with the next.
                tracing::warn!(%vault, error_kind = %error, "vault compaction failed; backing off");
                if let Err(error) =
                    sqlx::query("UPDATE vaults SET last_compacted_at=now() WHERE vault_id=$1")
                        .bind(vault)
                        .execute(db)
                        .await
                {
                    tracing::warn!(%vault, error_kind = %error, "vault compaction backoff failed");
                }
            }
        }
    }
    Ok(removed)
}

/// One vault's pass in a single transaction (see `compact_records`).
pub(super) async fn compact_vault(db: &PgPool, vault: Uuid) -> Result<u64, sqlx::Error> {
    let has_candidates: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT EXISTS(SELECT 1 FROM record_supersessions WHERE vault_id=$1) OR EXISTS(SELECT 1 FROM record_compaction WHERE vault_id=$1 AND terminal AND created_at <= now()-interval '{TERMINAL_RETENTION}')"
    )))
    .bind(vault)
    .fetch_one(db)
    .await?;
    if !has_candidates {
        sqlx::query("UPDATE vaults SET last_compacted_at=now() WHERE vault_id=$1")
            .bind(vault)
            .execute(db)
            .await?;
        return Ok(0);
    }
    let mut removed = 0;
    let mut tx = db.begin().await?;
    // Ingest allocates cursors under this lock, so the floor and the graph
    // read below are stable for this pass. The roster is re-checked here.
    let floor: i64 =
        sqlx::query_scalar("SELECT replay_floor_cursor FROM vaults WHERE vault_id=$1 FOR UPDATE")
            .bind(vault)
            .fetch_one(&mut *tx)
            .await?;
    let fenced: bool = sqlx::query_scalar(ROSTER_FENCED)
        .bind(vault)
        .fetch_one(&mut *tx)
        .await?;
    if !fenced {
        tx.commit().await?;
        return Ok(0);
    }
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT s.by_cursor, t.cursor AS target_cursor, (t.purpose='event' AND t.cursor<>s.by_cursor AND (CASE WHEN t.wire_flags IS NOT NULL THEN (t.wire_flags & {WIRE_FLAG_OWNER_ONLY}) = 0 ELSE t.envelope->'owner_only' IS DISTINCT FROM 'true'::jsonb END) AND (tm.cursor IS NOT NULL OR t.producer_device_id=r.producer_device_id)) AS eligible, (CASE WHEN t.cursor IS NULL THEN FALSE WHEN t.wire_flags IS NOT NULL THEN (t.wire_flags & {WIRE_FLAG_PUBLISHER_PIN}) <> 0 ELSE publisher_pin_marked(t.origin_tag, t.envelope) END) AS pin, (t.cursor<=$2 AND (tm.terminal IS DISTINCT FROM TRUE OR tm.created_at <= now()-interval '{TERMINAL_RETENTION}')) AS deletable, c.producer_sequence IS NOT NULL AS resolved FROM record_supersessions s JOIN encrypted_records r ON r.vault_id=s.vault_id AND r.cursor=s.by_cursor LEFT JOIN encrypted_records t ON t.vault_id=s.vault_id AND t.producer_device_id=s.target_producer_device_id AND t.producer_sequence=s.target_producer_sequence LEFT JOIN record_compaction tm ON tm.vault_id=t.vault_id AND tm.cursor=t.cursor LEFT JOIN compacted_records c ON c.vault_id=s.vault_id AND c.producer_device_id=s.target_producer_device_id AND c.producer_sequence=s.target_producer_sequence WHERE s.vault_id=$1 ORDER BY s.by_cursor LIMIT $3")))
        .bind(vault).bind(floor).bind(COMPACTION_EDGE_LIMIT).fetch_all(&mut *tx).await?;
    let incomplete_from = (rows.len() as i64 == COMPACTION_EDGE_LIMIT)
        .then(|| rows.last().map(|row| row.get::<i64, _>("by_cursor")))
        .flatten();
    let edges: Vec<Edge> = rows
        .iter()
        .map(|row| {
            let target = match row.get::<Option<i64>, _>("target_cursor") {
                Some(_)
                    if row.get::<Option<bool>, _>("eligible") == Some(true)
                        && row.get::<bool, _>("pin") =>
                {
                    Target::Resolved
                }
                Some(cursor) if row.get::<Option<bool>, _>("eligible") == Some(true) => {
                    Target::Valid {
                        cursor,
                        deletable: row.get::<Option<bool>, _>("deletable") == Some(true),
                    }
                }
                Some(_) => Target::Protected,
                None if row.get::<bool, _>("resolved") => Target::Resolved,
                None => Target::Pending,
            };
            Edge {
                replacement: row.get("by_cursor"),
                target,
            }
        })
        .collect();
    let expired_roots: Vec<ExpiredRoot> = sqlx::query(sqlx::AssertSqlSafe(format!("SELECT m.cursor, ARRAY(SELECT o.cursor FROM record_compaction o WHERE o.vault_id=m.vault_id AND o.compaction_key=m.compaction_key AND o.cursor<>m.cursor ORDER BY o.cursor LIMIT $4) AS same_key FROM record_compaction m JOIN encrypted_records e ON e.vault_id=m.vault_id AND e.cursor=m.cursor WHERE m.vault_id=$1 AND m.terminal AND e.purpose='event' AND NOT (CASE WHEN e.wire_flags IS NOT NULL THEN (e.wire_flags & {WIRE_FLAG_PUBLISHER_PIN}) <> 0 ELSE publisher_pin_marked(e.origin_tag, e.envelope) END) AND m.cursor<=$2 AND m.created_at <= now()-interval '{TERMINAL_RETENTION}' ORDER BY m.cursor LIMIT $3")))
        .bind(vault)
        .bind(floor)
        .bind(COMPACTION_ROOT_LIMIT)
        .bind(COMPACTION_SAME_KEY_LIMIT)
        .fetch_all(&mut *tx)
        .await?
        .into_iter()
        .map(|row| {
            let same_key: Vec<i64> = row.get("same_key");
            ExpiredRoot {
                cursor: row.get("cursor"),
                same_key_truncated: same_key.len() as i64 == COMPACTION_SAME_KEY_LIMIT,
                same_key,
            }
        })
        .collect();
    let (cursors, batch_limited) = select_compaction(
        &edges,
        &expired_roots,
        incomplete_from,
        COMPACTION_BATCH_ROWS,
    );
    let saturated = incomplete_from.is_some()
        || batch_limited
        || expired_roots.len() as i64 == COMPACTION_ROOT_LIMIT;
    if !cursors.is_empty() {
        sqlx::query("INSERT INTO compacted_records(vault_id,producer_device_id,producer_sequence,envelope_id,command_id,cipher_digest,original_cursor,origin_tag) SELECT vault_id,producer_device_id,producer_sequence,envelope_id,command_id,cipher_digest,cursor,origin_tag FROM encrypted_records WHERE vault_id=$1 AND cursor=ANY($2)")
            .bind(vault).bind(&cursors).execute(&mut *tx).await?;
        sqlx::query("DELETE FROM record_supersessions WHERE vault_id=$1 AND by_cursor = ANY($2)")
            .bind(vault)
            .bind(&cursors)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM record_compaction WHERE vault_id=$1 AND cursor = ANY($2)")
            .bind(vault)
            .bind(&cursors)
            .execute(&mut *tx)
            .await?;
        sqlx::query("SET LOCAL peppy.compaction = 'on'")
            .execute(&mut *tx)
            .await?;
        let count =
            sqlx::query("DELETE FROM encrypted_records WHERE vault_id=$1 AND cursor = ANY($2)")
                .bind(vault)
                .bind(&cursors)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        if count != cursors.len() as u64 {
            // The vault lock makes this impossible; never commit a partial ledger.
            return Err(sqlx::Error::Protocol(
                "compaction deleted an unexpected row count".into(),
            ));
        }
        sqlx::query(
            "UPDATE vaults SET compaction_generation=compaction_generation+1 WHERE vault_id=$1",
        )
        .bind(vault)
        .execute(&mut *tx)
        .await?;
        removed = count;
    }
    // Processed (even when nothing was eligible) so other vaults rotate in.
    // A saturated vault becomes due again after the backlog retry window.
    sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE vaults SET last_compacted_at=CASE WHEN $2 THEN now()-interval '{COMPACTION_INTERVAL}'+interval '{COMPACTION_BACKLOG_RETRY}' ELSE now() END WHERE vault_id=$1")))
        .bind(vault)
        .bind(saturated)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(removed)
}
