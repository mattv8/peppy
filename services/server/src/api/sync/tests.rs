#[test]
fn manifest_page_keeps_cursor_and_continuation_as_decimal_strings() {
    let page = super::SnapshotManifestPage {
        high_water_cursor: "42".into(),
        compaction_generation: "3".into(),
        next_after: super::next_after_cursor(Some(41), 42),
        entries: vec![super::SnapshotManifestEntry {
            cursor: 41_i64.to_string(),
            digest: "ab".into(),
            flags: 0,
        }],
    };
    let json = serde_json::to_value(page).unwrap();
    assert_eq!(json["entries"][0]["cursor"], "41");
    assert_eq!(json["next_after"], "41");
    assert_eq!(super::next_after_cursor(Some(42), 42), None);
}
use super::*;
use std::collections::BTreeSet;

fn native_golden(name: &str, actual: &str) {
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../packages/contracts/fixtures/server")
        .join(name);
    if std::env::var_os("UPDATE_GOLDENS").is_some() {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, actual).unwrap();
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!("{}: {error}; regenerate with UPDATE_GOLDENS=1 cargo test -p peppy-server native_sync_response_goldens", path.display())
    });
    let actual: Value = serde_json::from_str(actual).unwrap();
    let expected: Value = serde_json::from_str(&expected).unwrap();
    assert_eq!(
        actual,
        expected,
        "{} differs; regenerate with UPDATE_GOLDENS=1 cargo test -p peppy-server native_sync_response_goldens",
        path.display()
    );
}

#[tokio::test]
async fn native_sync_response_goldens() {
    let record = || CursorRecord {
        cursor: 1,
        envelope: RawValue::from_string(
            json!({
                "protocol_version": 1,
                "envelope_id": "22222222-2222-4222-8222-222222222222",
                "command_id": null,
                "vault_id": "11111111-1111-4111-8111-111111111111",
                "producer_device_id": "33333333-3333-4333-8333-333333333333",
                "producer_sequence": "1",
                "key_epoch": 1,
                "crypto_suite": 1,
                "profile_fingerprint": "00".repeat(32),
                "purpose": "event",
                "route": null,
                "ciphertext": "AA==",
            })
            .to_string(),
        )
        .unwrap(),
    };
    let samples = [
        (
            "events.200.json",
            serde_json::to_value(EventsPage {
                high_water_cursor: "1".into(),
                replay_floor_cursor: "0".into(),
                next_after: None,
                events: vec![record()],
            })
            .unwrap(),
        ),
        (
            "snapshot-records.200.json",
            serde_json::to_value(SnapshotPage {
                high_water_cursor: "1".into(),
                compaction_generation: "1".into(),
                next_after: None,
                records: vec![record()],
            })
            .unwrap(),
        ),
        (
            "events-more.200.json",
            serde_json::to_value(EventsPage {
                high_water_cursor: "2".into(),
                replay_floor_cursor: "0".into(),
                next_after: Some("1".into()),
                events: vec![record()],
            })
            .unwrap(),
        ),
        (
            "snapshot-records-more.200.json",
            serde_json::to_value(SnapshotPage {
                high_water_cursor: "2".into(),
                compaction_generation: "1".into(),
                next_after: Some("1".into()),
                records: vec![record()],
            })
            .unwrap(),
        ),
        (
            "snapshot-manifest.200.json",
            serde_json::to_value(SnapshotManifestPage {
                high_water_cursor: "1".into(),
                compaction_generation: "1".into(),
                next_after: None,
                entries: vec![SnapshotManifestEntry {
                    cursor: "1".into(),
                    digest: "00".repeat(32),
                    flags: 0,
                }],
            })
            .unwrap(),
        ),
    ];
    for (name, value) in samples {
        native_golden(
            name,
            &(serde_json::to_string_pretty(&value).unwrap() + "\n"),
        );
    }
    let response = Resync {
        reason: ResyncReason::CursorExpired,
        high_water: 10,
        replay_floor: 5,
    }
    .into_response();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    native_golden("events.409.json", std::str::from_utf8(&body).unwrap());
    let response = ApiError(StatusCode::FORBIDDEN, "owner_required").into_response();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    native_golden(
        "owner-required.403.json",
        std::str::from_utf8(&body).unwrap(),
    );
}

fn roots(cursors: &[i64]) -> Vec<ExpiredRoot> {
    cursors
        .iter()
        .map(|&cursor| ExpiredRoot {
            cursor,
            same_key: Vec::new(),
            same_key_truncated: false,
        })
        .collect()
}

fn valid(replacement: i64, cursor: i64) -> Edge {
    Edge {
        replacement,
        target: Target::Valid {
            cursor,
            deletable: true,
        },
    }
}

#[test]
fn compaction_selection_collapses_chains_and_keeps_cycles_and_ancestors() {
    // 1 <- 2 <- 3: both ancestors go together.
    assert_eq!(
        select_compaction(&[valid(2, 1), valid(3, 2)], &[], None, 100).0,
        vec![1, 2]
    );
    // A pure cycle has no representative.
    assert!(
        select_compaction(&[valid(2, 1), valid(1, 2)], &[], None, 100)
            .0
            .is_empty()
    );
    // A cycle with an exit collapses into the exit.
    assert_eq!(
        select_compaction(&[valid(2, 1), valid(1, 2), valid(3, 1)], &[], None, 100).0,
        vec![1, 2]
    );
    // 2 cannot go while its own target 1 is not deletable (young terminal):
    // removing 2 would strand 1 without its superseder.
    let young = Edge {
        replacement: 2,
        target: Target::Valid {
            cursor: 1,
            deletable: false,
        },
    };
    assert!(
        select_compaction(&[young, valid(3, 2)], &[], None, 100)
            .0
            .is_empty()
    );
    // Batch truncation re-applies the ancestor rule: {1} alone is fine, {2} alone is not.
    // The pass was batch-limited (closed set {1,2} exceeded batch 1), so the
    // saturation flag is set even though the re-close shrinks the result to [1].
    assert_eq!(
        select_compaction(&[valid(2, 1), valid(3, 2)], &[], None, 1),
        (vec![1], true)
    );
    // Pending targets hold their replacement; protected ones neither authorize nor block.
    let pending = Edge {
        replacement: 2,
        target: Target::Pending,
    };
    assert_eq!(
        select_compaction(&[valid(2, 1), pending, valid(3, 2)], &[], None, 100).0,
        vec![1]
    );
    let protected = Edge {
        replacement: 2,
        target: Target::Protected,
    };
    assert_eq!(
        select_compaction(&[protected, valid(3, 2)], &[], None, 100).0,
        vec![2]
    );
    // Rows at/after a truncated edge page may be incomplete and are never removed.
    assert_eq!(
        select_compaction(&[valid(2, 1), valid(3, 2)], &[], Some(2), 100).0,
        vec![1]
    );

    // Expired terminal roots expire with their whole ancestry.
    assert_eq!(
        select_compaction(&[valid(2, 1)], &roots(&[2]), None, 100).0,
        vec![1, 2]
    );
    assert_eq!(select_compaction(&[], &roots(&[5]), None, 100).0, vec![5]);
    let resolved = Edge {
        replacement: 2,
        target: Target::Resolved,
    };
    assert_eq!(
        select_compaction(&[resolved], &roots(&[2]), None, 100).0,
        vec![2]
    );
    // ... but not while any reference in its ancestry is unsafe or not yet
    // deletable: the root stays (its superseded post still goes normally).
    let pending = Edge {
        replacement: 2,
        target: Target::Pending,
    };
    assert_eq!(
        select_compaction(&[valid(2, 1), pending], &roots(&[2]), None, 100).0,
        vec![1]
    );
    let protected = Edge {
        replacement: 2,
        target: Target::Protected,
    };
    assert_eq!(
        select_compaction(&[valid(2, 1), protected], &roots(&[2]), None, 100).0,
        vec![1]
    );
    let young = Edge {
        replacement: 2,
        target: Target::Valid {
            cursor: 1,
            deletable: false,
        },
    };
    assert!(
        select_compaction(&[young], &roots(&[2]), None, 100)
            .0
            .is_empty()
    );
    let deep_pending = Edge {
        replacement: 1,
        target: Target::Pending,
    };
    assert!(
        select_compaction(&[valid(2, 1), deep_pending], &roots(&[2]), None, 100)
            .0
            .is_empty()
    );
    // A superseded terminal is not a root (handled by the representative rule),
    // and a root whose rows may be truncated never expires.
    assert_eq!(
        select_compaction(&[valid(3, 2)], &roots(&[2]), None, 100).0,
        vec![2]
    );
    assert!(
        select_compaction(&[], &roots(&[5]), Some(5), 100)
            .0
            .is_empty()
    );
    // Same-key survivors outside the ancestry keep the root; members don't.
    let guarded = |same_key: Vec<i64>, truncated: bool| {
        vec![ExpiredRoot {
            cursor: 2,
            same_key,
            same_key_truncated: truncated,
        }]
    };
    assert_eq!(
        select_compaction(&[valid(2, 1)], &guarded(vec![1, 9], false), None, 100).0,
        vec![1]
    );
    assert_eq!(
        select_compaction(&[valid(2, 1)], &guarded(vec![1], false), None, 100).0,
        vec![1, 2]
    );
    assert!(
        select_compaction(&[], &guarded(vec![], true), None, 100)
            .0
            .is_empty()
    );
}

/// `1 <- 2 <- ... <- len`: each record supersedes its predecessor.
fn chain(len: i64) -> Vec<Edge> {
    (1..len).map(|cursor| valid(cursor + 1, cursor)).collect()
}

#[test]
fn chains_of_any_length_keep_only_the_newest_record() {
    for len in [2, 64, 65, 66, 67, 200, 5_201] {
        assert_eq!(
            select_compaction(&chain(len), &[], None, COMPACTION_BATCH_ROWS).0,
            (1..len).collect::<Vec<_>>(),
            "chain of {len} records"
        );
    }
}

#[test]
fn long_chain_keeps_the_record_at_a_young_held_or_incomplete_position_and_newer_ones() {
    const LEN: i64 = 200;
    const AT: i64 = 100;
    let older: Vec<i64> = (1..AT).collect();
    // Young terminal AT: its superseder names a target that may not be removed yet.
    let young: Vec<Edge> = (1..LEN)
        .map(|cursor| Edge {
            replacement: cursor + 1,
            target: Target::Valid {
                cursor,
                deletable: cursor != AT,
            },
        })
        .collect();
    assert_eq!(
        select_compaction(&young, &[], None, COMPACTION_BATCH_ROWS).0,
        older,
        "young terminal at {AT}"
    );
    // AT itself holds a pending reference.
    let mut held = chain(LEN);
    held.push(Edge {
        replacement: AT,
        target: Target::Pending,
    });
    assert_eq!(
        select_compaction(&held, &[], None, COMPACTION_BATCH_ROWS).0,
        older,
        "held replacement at {AT}"
    );
    // Rows from AT on may be incomplete.
    assert_eq!(
        select_compaction(&chain(LEN), &[], Some(AT), COMPACTION_BATCH_ROWS).0,
        older,
        "incomplete rows from {AT}"
    );
}

#[test]
fn long_cycles_remain_without_an_exit_and_collapse_into_an_exit() {
    const LEN: i64 = 300;
    let mut edges = chain(LEN);
    edges.push(valid(1, LEN));
    assert!(
        select_compaction(&edges, &[], None, COMPACTION_BATCH_ROWS)
            .0
            .is_empty()
    );
    edges.push(valid(LEN + 1, 1));
    assert_eq!(
        select_compaction(&edges, &[], None, COMPACTION_BATCH_ROWS).0,
        (1..=LEN).collect::<Vec<_>>()
    );
}

#[test]
fn batch_truncation_on_a_long_chain_removes_the_oldest_records() {
    assert_eq!(
        select_compaction(&chain(500), &[], None, 10),
        ((1..=10).collect::<Vec<_>>(), true)
    );
    assert_eq!(
        select_compaction(&chain(500), &[], None, 1),
        (vec![1], true)
    );
}

#[test]
fn batch_saturation_flag_reflects_the_pre_truncation_closed_set() {
    // Out-of-order supersession: record 5 supersedes target 400, which carries
    // a larger cursor (a late arrival the design supports via `Target::Pending`
    // while pending). The closed set before truncation is {1..=499} (499
    // records), so a `batch=10` pass IS batch-limited. But `take(10)` keeps
    // {1..=10}, and the re-close drops 5 (its target 400 lies beyond the cut)
    // and cascades through 5's successors 6..=10, leaving {1, 2, 3, 4}. Before
    // the fix this pass was misclassified as unsaturated: the caller used
    // `cursors.len() (4) == batch (10)` as the saturation proxy.
    let mut edges = chain(500);
    edges.push(valid(5, 400));
    let (cursors, batch_limited) = select_compaction(&edges, &[], None, 10);
    assert_eq!(cursors, vec![1, 2, 3, 4]);
    assert!(
        batch_limited,
        "out-of-order edge: pass must be batch-limited"
    );
    // The brute-force reference agrees on both the cursors and the flag.
    assert_eq!(
        (cursors, batch_limited),
        reference_selection(&edges, &[], None, 10)
    );

    // A different out-of-order position cascades further but stays batch-limited.
    let mut edges = chain(500);
    edges.push(valid(3, 450));
    let (cursors, batch_limited) = select_compaction(&edges, &[], None, 10);
    assert_eq!(cursors, vec![1, 2]);
    assert!(batch_limited);

    // In-order truncation never shrinks the set, but the pass is still
    // batch-limited (pre-truncation 499 > 10).
    let (cursors, batch_limited) = select_compaction(&chain(500), &[], None, 10);
    assert_eq!(cursors, (1..=10).collect::<Vec<_>>());
    assert!(batch_limited);

    // A pass whose closed set fits the batch is not batch-limited.
    let (cursors, batch_limited) = select_compaction(&chain(5), &[], None, 100);
    assert_eq!(cursors, vec![1, 2, 3, 4]);
    assert!(!batch_limited);

    // `usize::MAX` never truncates, regardless of chain length.
    let (cursors, batch_limited) = select_compaction(&chain(500), &[], None, usize::MAX);
    assert_eq!(cursors, (1..500).collect::<Vec<_>>());
    assert!(!batch_limited);

    // `incomplete_from` and the batch bound are independent causes of
    // saturation: a batch-limited pass that is also edge-incomplete still
    // reports `batch_limited` so the caller can OR the two together.
    let (cursors, batch_limited) = select_compaction(&chain(500), &[], Some(100), 10);
    assert_eq!(cursors, (1..=10).collect::<Vec<_>>());
    assert!(batch_limited);
}

#[test]
fn expired_root_under_a_deep_chain_expires_with_its_whole_ancestry() {
    for len in [65, 200] {
        assert_eq!(
            select_compaction(&chain(len), &roots(&[len]), None, COMPACTION_BATCH_ROWS).0,
            (1..=len).collect::<Vec<_>>(),
            "root under a chain of {len}"
        );
    }
}

#[test]
fn deep_unsafe_ancestor_keeps_the_expired_root_and_the_ordinary_rule_still_applies() {
    const LEN: i64 = 200;
    // Ancestor 10 is 190 supersessions below the root 200.
    const DEEP: i64 = 10;
    let mut not_deletable = chain(LEN);
    not_deletable.retain(|edge| edge.replacement != DEEP + 1);
    not_deletable.push(Edge {
        replacement: DEEP + 1,
        target: Target::Valid {
            cursor: DEEP,
            deletable: false,
        },
    });
    assert_eq!(
        select_compaction(&not_deletable, &roots(&[LEN]), None, COMPACTION_BATCH_ROWS).0,
        (1..DEEP).collect::<Vec<_>>(),
        "not deletable ancestor"
    );
    let mut pending = chain(LEN);
    pending.push(Edge {
        replacement: DEEP,
        target: Target::Pending,
    });
    assert_eq!(
        select_compaction(&pending, &roots(&[LEN]), None, COMPACTION_BATCH_ROWS).0,
        (1..DEEP).collect::<Vec<_>>(),
        "pending ancestor"
    );
    let mut protected = chain(LEN);
    protected.push(Edge {
        replacement: DEEP,
        target: Target::Protected,
    });
    assert_eq!(
        select_compaction(&protected, &roots(&[LEN]), None, COMPACTION_BATCH_ROWS).0,
        (1..LEN).collect::<Vec<_>>(),
        "protected ancestor: the ordinary rule still removes 1..=199"
    );
}

#[test]
fn ancestry_budget_keeps_the_walked_root_and_every_later_root() {
    // 2001 <- ... <- 2020: the root 2020 needs 19 supersession edges.
    let edges: Vec<Edge> = (2001..2020)
        .map(|cursor| valid(cursor + 1, cursor))
        .collect();
    let expired = roots(&[1000, 2020, 3000]);
    // Budget 10: the walk of 2020 stops, so 2020 and the later root 3000 are kept.
    assert_eq!(
        select_compaction_within(&edges, &expired, None, COMPACTION_BATCH_ROWS, 10).0,
        [vec![1000], (2001..2020).collect()].concat()
    );
    // Budget 19: exactly enough for the walk of 2020, so every root expires.
    assert_eq!(
        select_compaction_within(&edges, &expired, None, COMPACTION_BATCH_ROWS, 19).0,
        [vec![1000], (2001..=2020).collect(), vec![3000]].concat()
    );
}

#[test]
fn quarter_million_record_chains_complete_in_one_pass() {
    const LEN: i64 = 250_000;
    assert_eq!(
        select_compaction(&chain(LEN), &[], None, usize::MAX).0,
        (1..LEN).collect::<Vec<_>>()
    );
    // The oldest target is not deletable: every superseder is stranded in turn.
    let mut young = chain(LEN);
    young[0] = Edge {
        replacement: 2,
        target: Target::Valid {
            cursor: 1,
            deletable: false,
        },
    };
    assert!(
        select_compaction(&young, &[], None, usize::MAX)
            .0
            .is_empty()
    );
}

#[test]
fn one_target_with_thousands_of_expired_replacements_completes() {
    const REPLACEMENTS: i64 = 5_000;
    let edges: Vec<Edge> = (2..=REPLACEMENTS + 1)
        .map(|replacement| valid(replacement, 1))
        .collect();
    let expired: Vec<i64> = (2..=REPLACEMENTS + 1).collect();
    assert_eq!(
        select_compaction(&edges, &roots(&expired), None, usize::MAX).0,
        (1..=REPLACEMENTS + 1).collect::<Vec<_>>()
    );
}

/// Records reachable from `start` through `next`, excluding `start` unless it is reached again.
fn reachable(start: i64, next: impl Fn(i64) -> Vec<i64>) -> BTreeSet<i64> {
    let mut seen = BTreeSet::new();
    let mut frontier = vec![start];
    while let Some(node) = frontier.pop() {
        for reached in next(node) {
            if seen.insert(reached) {
                frontier.push(reached);
            }
        }
    }
    seen
}

/// Brute-force reference written from the documented rules only: naive
/// reachability per record, a naive fixed point, a naive ancestry per root,
/// no depth cap. It shares no code with `select_compaction`.
fn reference_selection(
    edges: &[Edge],
    roots: &[ExpiredRoot],
    incomplete_from: Option<i64>,
    batch: usize,
) -> (Vec<i64>, bool) {
    // (replacement, target) of every valid reference.
    let valid_refs: Vec<(i64, i64)> = edges
        .iter()
        .filter_map(|edge| match edge.target {
            Target::Valid { cursor, .. } => Some((edge.replacement, cursor)),
            _ => None,
        })
        .collect();
    let targets: BTreeSet<i64> = valid_refs.iter().map(|&(_, target)| target).collect();
    let deletable = |x: i64| {
        edges.iter().any(
            |edge| matches!(edge.target, Target::Valid { cursor, deletable: true } if cursor == x),
        )
    };
    let held = |x: i64| {
        edges
            .iter()
            .any(|edge| edge.replacement == x && matches!(edge.target, Target::Pending))
    };
    let unresolved = |x: i64| {
        edges.iter().any(|edge| {
            edge.replacement == x && matches!(edge.target, Target::Pending | Target::Protected)
        })
    };
    let complete = |x: i64| incomplete_from.is_none_or(|cut| x < cut);
    // Records that supersede `x`, directly or through a chain of valid references.
    let superseders = |x: i64| {
        reachable(x, |node| {
            valid_refs
                .iter()
                .filter(|&&(_, target)| target == node)
                .map(|&(by, _)| by)
                .collect()
        })
    };
    // Records that `x` supersedes, directly or through a chain of valid references.
    let superseded = |x: i64| {
        reachable(x, |node| {
            valid_refs
                .iter()
                .filter(|&&(by, _)| by == node)
                .map(|&(_, target)| target)
                .collect()
        })
    };

    // Rule (a) and (b): deletable, complete, not held, and a representative is reachable.
    let mut chosen: BTreeSet<i64> = targets
        .iter()
        .copied()
        .filter(|&target| {
            deletable(target)
                && complete(target)
                && !held(target)
                && superseders(target)
                    .iter()
                    .any(|record| !targets.contains(record))
        })
        .collect();
    // Expired roots: whole ancestry, when every part of it may go.
    for root in roots {
        let cursor = root.cursor;
        if root.same_key_truncated
            || targets.contains(&cursor)
            || !complete(cursor)
            || unresolved(cursor)
        {
            continue;
        }
        let ancestry = superseded(cursor);
        let safe = ancestry
            .iter()
            .all(|&record| deletable(record) && complete(record) && !unresolved(record));
        let same_key_inside = root.same_key.iter().all(|key| ancestry.contains(key));
        if safe && same_key_inside {
            chosen.insert(cursor);
            chosen.extend(ancestry);
        }
    }
    // Rule (c): a record stays only while every valid target it supersedes stays.
    let close = |mut kept: BTreeSet<i64>| loop {
        let next: BTreeSet<i64> = kept
            .iter()
            .copied()
            .filter(|&record| {
                valid_refs
                    .iter()
                    .all(|&(by, target)| by != record || kept.contains(&target))
            })
            .collect();
        if next.len() == kept.len() {
            return next;
        }
        kept = next;
    };
    let mut chosen = close(chosen);
    let batch_limited = chosen.len() > batch;
    if batch_limited {
        chosen = close(chosen.into_iter().take(batch).collect());
    }
    (chosen.into_iter().collect(), batch_limited)
}

/// Small seeded xorshift generator: the tests need no randomness crate.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }

    fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// A value in `0..bound`; `bound` must be positive.
    fn below(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn record(&mut self, nodes: i64) -> i64 {
        1 + self.below(nodes as u64) as i64
    }
}

/// A random graph for `seed`: valid, not-deletable, pending, protected and
/// resolved references, cycles, truncated rows, batch limits and expired
/// roots with same-key lists. Every eighth graph holds a chain deeper than
/// the old walk cap; the reference has no cap.
fn random_graph(seed: u64) -> (Vec<Edge>, Vec<ExpiredRoot>, Option<i64>, usize) {
    let mut rng = Rng::new(seed);
    let deep = seed.is_multiple_of(8);
    let nodes = (if deep {
        66 + rng.below(25)
    } else {
        1 + rng.below(12)
    }) as i64;
    let deletable: Vec<bool> = (0..=nodes).map(|_| rng.chance(80)).collect();
    let incomplete_from = rng.chance(25).then(|| rng.record(nodes));
    let mut edges = Vec::new();
    if deep {
        // Mostly one long supersession chain, deeper than the old walk cap.
        for cursor in 1..nodes {
            if rng.chance(98) {
                edges.push(Edge {
                    replacement: cursor + 1,
                    target: Target::Valid {
                        cursor,
                        deletable: deletable[cursor as usize],
                    },
                });
            }
        }
    }
    for _ in 0..rng.below(3 * nodes as u64 + 1) {
        let replacement = rng.record(nodes);
        let target = match rng.below(100) {
            0..=69 => {
                let cursor = if replacement > 1 && rng.chance(60) {
                    replacement - 1
                } else {
                    rng.record(nodes)
                };
                if cursor == replacement {
                    Target::Protected
                } else {
                    Target::Valid {
                        cursor,
                        deletable: deletable[cursor as usize],
                    }
                }
            }
            70..=79 => Target::Pending,
            80..=89 => Target::Protected,
            _ => Target::Resolved,
        };
        edges.push(Edge {
            replacement,
            target,
        });
    }
    let mut expired = Vec::new();
    for cursor in 1..=nodes {
        if !rng.chance(35) {
            continue;
        }
        let mut same_key: Vec<i64> = (0..rng.below(3))
            .map(|_| rng.record(nodes))
            .filter(|&key| key != cursor)
            .collect();
        same_key.sort_unstable();
        same_key.dedup();
        expired.push(ExpiredRoot {
            cursor,
            same_key,
            same_key_truncated: rng.chance(5),
        });
    }
    let batch = if rng.chance(40) {
        1 + rng.below(nodes as u64 + 1) as usize
    } else {
        COMPACTION_BATCH_ROWS
    };
    (edges, expired, incomplete_from, batch)
}

#[test]
fn selection_matches_a_brute_force_reference_on_random_graphs() {
    for seed in 1..=6_000 {
        let (edges, expired, incomplete_from, batch) = random_graph(seed);
        assert_eq!(
            select_compaction(&edges, &expired, incomplete_from, batch),
            reference_selection(&edges, &expired, incomplete_from, batch),
            "selection differs from the reference at seed {seed}"
        );
    }
}

/// Edges, expired roots, `incomplete_from`, batch, and the expected selection.
type DocumentedCase = (Vec<Edge>, Vec<ExpiredRoot>, Option<i64>, usize, Vec<i64>);

#[test]
fn reference_agrees_with_every_documented_example() {
    let guarded = |same_key: Vec<i64>, same_key_truncated: bool| {
        vec![ExpiredRoot {
            cursor: 2,
            same_key,
            same_key_truncated,
        }]
    };
    let young_1 = || Edge {
        replacement: 2,
        target: Target::Valid {
            cursor: 1,
            deletable: false,
        },
    };
    let pending_at = |replacement| Edge {
        replacement,
        target: Target::Pending,
    };
    let protected_at = |replacement| Edge {
        replacement,
        target: Target::Protected,
    };
    let resolved_2 = || Edge {
        replacement: 2,
        target: Target::Resolved,
    };
    // (edges, roots, incomplete_from, batch, expected)
    let cases: Vec<DocumentedCase> = vec![
        (
            vec![valid(2, 1), valid(3, 2)],
            vec![],
            None,
            100,
            vec![1, 2],
        ),
        (vec![valid(2, 1), valid(1, 2)], vec![], None, 100, vec![]),
        (
            vec![valid(2, 1), valid(1, 2), valid(3, 1)],
            vec![],
            None,
            100,
            vec![1, 2],
        ),
        (vec![young_1(), valid(3, 2)], vec![], None, 100, vec![]),
        (vec![valid(2, 1), valid(3, 2)], vec![], None, 1, vec![1]),
        (
            vec![valid(2, 1), pending_at(2), valid(3, 2)],
            vec![],
            None,
            100,
            vec![1],
        ),
        (
            vec![protected_at(2), valid(3, 2)],
            vec![],
            None,
            100,
            vec![2],
        ),
        (
            vec![valid(2, 1), valid(3, 2)],
            vec![],
            Some(2),
            100,
            vec![1],
        ),
        (vec![valid(2, 1)], roots(&[2]), None, 100, vec![1, 2]),
        (vec![], roots(&[5]), None, 100, vec![5]),
        (vec![resolved_2()], roots(&[2]), None, 100, vec![2]),
        (
            vec![valid(2, 1), pending_at(2)],
            roots(&[2]),
            None,
            100,
            vec![1],
        ),
        (
            vec![valid(2, 1), protected_at(2)],
            roots(&[2]),
            None,
            100,
            vec![1],
        ),
        (vec![young_1()], roots(&[2]), None, 100, vec![]),
        (
            vec![valid(2, 1), pending_at(1)],
            roots(&[2]),
            None,
            100,
            vec![],
        ),
        (vec![valid(3, 2)], roots(&[2]), None, 100, vec![2]),
        (vec![], roots(&[5]), Some(5), 100, vec![]),
        (
            vec![valid(2, 1)],
            guarded(vec![1, 9], false),
            None,
            100,
            vec![1],
        ),
        (
            vec![valid(2, 1)],
            guarded(vec![1], false),
            None,
            100,
            vec![1, 2],
        ),
        (vec![], guarded(vec![], true), None, 100, vec![]),
    ];
    for (index, (edges, expired, incomplete_from, batch, expected)) in cases.into_iter().enumerate()
    {
        assert_eq!(
            reference_selection(&edges, &expired, incomplete_from, batch).0,
            expected,
            "reference, documented example {index}"
        );
        let production = select_compaction(&edges, &expired, incomplete_from, batch);
        assert_eq!(
            production.0, expected,
            "production, documented example {index}"
        );
        assert_eq!(
            production.1,
            reference_selection(&edges, &expired, incomplete_from, batch).1,
            "saturation flag, documented example {index}"
        );
    }
}

#[test]
fn resync_classifies_expired_and_ahead_cursors() {
    assert_eq!(Resync::classify(5, 10, 5), None);
    assert_eq!(Resync::classify(10, 10, 0), None);
    assert_eq!(
        Resync::classify(4, 10, 5).map(|r| r.reason),
        Some(ResyncReason::CursorExpired)
    );
    assert_eq!(
        Resync::classify(11, 10, 0).map(|r| r.reason),
        Some(ResyncReason::CursorAhead)
    );
}

#[test]
fn cursor_and_page_parsing_are_bounded() {
    assert_eq!(parse_cursor("0").unwrap(), 0);
    assert!(parse_cursor("-1").is_err());
    assert!(parse_cursor("1.5").is_err());
    assert_eq!(page_limit(Some(0)), 1);
    assert_eq!(page_limit(Some(5_000)), i64::from(MAX_PAGE));
    assert_eq!(page_limit(None), i64::from(DEFAULT_PAGE));
    assert_eq!(interval_millis(Duration::MAX), MAX_INTERVAL_MILLIS);
}

#[test]
fn wire_flags_match_envelope_fields_and_sql_bit_positions() {
    use peppy_domain::{DeviceId, EnvelopeId, SourceSequence, VaultId};
    use peppy_protocol::{CompactionMetadata, Envelope, EnvelopePurpose, publisher_pin_origin_tag};

    assert_eq!(WIRE_FLAG_COMPACTION, 1);
    assert_eq!(WIRE_FLAG_ORIGIN_TAG, 2);
    assert_eq!(WIRE_FLAG_OWNER_ONLY, 4);
    assert_eq!(WIRE_FLAG_PUBLISHER_PIN, 8);

    let base = Envelope {
        protocol_version: 1,
        envelope_id: EnvelopeId::new(),
        command_id: None,
        vault_id: VaultId::new(),
        producer_device_id: DeviceId::new(),
        producer_sequence: SourceSequence(1),
        key_epoch: 1,
        crypto_suite: 1,
        profile_fingerprint: "00".repeat(32),
        purpose: EnvelopePurpose::Event,
        route: None,
        owner_only: false,
        compaction: None,
        origin_tag: None,
        ciphertext: vec![1, 2, 3],
    };
    assert_eq!(super::super::envelope_wire_flags(&base, false), 0);

    let mut with_compaction = base.clone();
    with_compaction.compaction = Some(CompactionMetadata {
        key: vec![0; 32],
        terminal: false,
        supersedes: vec![],
        checkpoint: false,
    });
    assert_eq!(
        super::super::envelope_wire_flags(&with_compaction, false),
        WIRE_FLAG_COMPACTION
    );

    let mut with_origin_and_owner = base.clone();
    with_origin_and_owner.origin_tag = Some([7; 32]);
    with_origin_and_owner.owner_only = true;
    assert_eq!(
        super::super::envelope_wire_flags(&with_origin_and_owner, false),
        WIRE_FLAG_ORIGIN_TAG | WIRE_FLAG_OWNER_ONLY
    );

    let mut pin = base.clone();
    pin.origin_tag = Some(publisher_pin_origin_tag(pin.envelope_id));
    assert_eq!(
        super::super::envelope_wire_flags(&pin, true),
        WIRE_FLAG_ORIGIN_TAG | WIRE_FLAG_PUBLISHER_PIN
    );
}

#[test]
fn cursor_report_due_matches_upsert_rules() {
    // Missing row is always due.
    assert!(cursor_report_due(None, 0, false, false));
    // Equal, fresh cursor skips writing even on last page or hello.
    assert!(!cursor_report_due(Some((10, false)), 10, true, false));
    assert!(!cursor_report_due(Some((10, false)), 10, false, true));
    // Equal, stale cursor is due.
    assert!(cursor_report_due(Some((10, true)), 10, false, false));
    // Forward progress on intermediate page skips writing; last page or hello writes.
    assert!(!cursor_report_due(Some((10, false)), 12, false, false));
    assert!(cursor_report_due(Some((10, false)), 12, true, false));
    assert!(cursor_report_due(Some((10, false)), 12, false, true));
    // Rewind is always due, even on an intermediate page.
    assert!(cursor_report_due(Some((10, false)), 8, false, false));
}

#[test]
fn prune_cut_respects_chunk_and_batch_bounds() {
    // Progress cut is clamped to newest and never exceeds floor + chunk_limit.
    assert_eq!(compute_prune_cut(0, 0, Some(500), 300, 1_000), 300);
    assert_eq!(
        compute_prune_cut(0, 5_000, Some(2_000), 5_000, 1_000),
        1_000
    );
    assert_eq!(compute_prune_cut(10, 5, None, 100, 1_000), 5);

    // Simulate one vault pass across 15_000 eligible rows: must advance in
    // 1_000-row chunks and cap total advance at PRUNE_BATCH_ROWS (10_000).
    let mut floor = 0_i64;
    let mut remaining = PRUNE_BATCH_ROWS;
    let mut chunks = Vec::new();
    while remaining > 0 {
        let chunk_limit = remaining.min(PRUNE_TX_CHUNK_ROWS);
        let cut = compute_prune_cut(floor, 15_000, None, 15_000, chunk_limit);
        if cut <= floor {
            break;
        }
        let advanced = cut - floor;
        chunks.push(advanced);
        floor = cut;
        remaining = remaining.saturating_sub(advanced);
        if advanced < chunk_limit {
            break;
        }
    }
    assert_eq!(chunks, vec![PRUNE_TX_CHUNK_ROWS; 10]);
    assert_eq!(floor, PRUNE_BATCH_ROWS);
}
