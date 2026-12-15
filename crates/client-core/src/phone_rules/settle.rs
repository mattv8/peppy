//! Send settlement, run by the gateway pass. A refusing rule retires a command that was never
//! attempted, the way epoch activation retires never-attempted older commands. A holding rule
//! touches nothing: it only counts the command once. Each call examines a bounded batch and keeps
//! a cursor so every command is reached over successive calls.

use super::bookkeeping::{
    Counter, MatchSpec, Subject, bump, mark_once, prune_marks, publish_match, store_cursor,
    stored_cursor, utc_day,
};
use super::evaluate::{RuleRef, SendRules, SendVerdict};
use crate::rcs_group;
use crate::rcs_group_create;
use crate::{
    CommandId, Ctx, Error, SendState, emit_status, parse, restore_guarded,
    retire_rcs_media_commands,
};
use rusqlite::{Connection, params};

/// Commands examined per call.
pub(crate) const SETTLE_BATCH: usize = 50;
const CURSOR_KEY: &str = "phone_rules_settlement_cursor";

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Settlement {
    pub(crate) refused: u32,
    pub(crate) held: u32,
    pub(crate) published: u32,
    pub(crate) retired: bool,
    pub(crate) more: bool,
}

/// Settles this gateway's unattempted commands against the active send rules. Changes nothing
/// under the restore guard, outside the active epoch, or without a sending rule.
pub(crate) fn settle(
    conn: &Connection,
    ctx: &Ctx,
    now_ms: i64,
    rules: &SendRules,
) -> Result<Settlement, Error> {
    let Some(epoch) = ctx.active_epoch else {
        return Ok(Settlement::default());
    };
    if restore_guarded(conn)? {
        return Ok(Settlement::default());
    }
    if rules.is_empty() {
        return Ok(Settlement::default());
    }
    prune_marks(conn, now_ms)?;
    let after = stored_cursor(conn, CURSOR_KEY)?.unwrap_or(0);
    let batch = candidates(conn, epoch, after)?;
    let mut settlement = Settlement::default();
    let mut last = after;
    for (order, command_id) in &batch {
        last = *order;
        match rules.verdict(conn, *command_id)? {
            SendVerdict::Refuse(rule) => {
                refuse(conn, ctx, *command_id, &rule, now_ms, &mut settlement)?
            }
            SendVerdict::Hold(rule) => {
                hold(conn, ctx, *command_id, &rule, now_ms, &mut settlement)?
            }
            SendVerdict::Proceed => {}
        }
    }
    let full = batch.len() == SETTLE_BATCH;
    settlement.more = full;
    store_cursor(conn, CURSOR_KEY, if full { last } else { 0 })?;
    Ok(settlement)
}

fn candidates(conn: &Connection, epoch: u32, after: i64) -> Result<Vec<(i64, CommandId)>, Error> {
    let mut statement = conn.prepare(
        "SELECT l.local_order,l.command_id FROM command_ledger l \
         WHERE l.local_order>?1 AND l.historical=0 AND l.retired=0 AND l.key_epoch=?2 \
         AND NOT EXISTS(SELECT 1 FROM attempts a WHERE a.command_id=l.command_id) \
         AND NOT EXISTS(SELECT 1 FROM rcs_media_send_ledger m WHERE m.command_id=l.command_id \
         AND (m.permit_at_ms IS NOT NULL OR m.state IN ('admitted','committed','submitted','outcome_unknown','accepted'))) \
         ORDER BY l.local_order LIMIT ?3",
    )?;
    let rows = statement
        .query_map(params![after, epoch, SETTLE_BATCH as i64], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(order, id)| Ok((order, parse::<CommandId>(&id)?)))
        .collect()
}

/// A refusal settles a command only while nothing else has decided it: no cancellation that already
/// won, no group create still in progress, no group create that ended in a terminal refusal, and no
/// send reason that says the message was not sent. An informational reason such as `create_not_rcs`
/// does not decide it. A deferred command is looked at again on a later pass.
fn refusal_may_settle(conn: &Connection, ctx: &Ctx, command_id: CommandId) -> Result<bool, Error> {
    if crate::cancellation_fenced(conn, command_id, &ctx.device_id)?
        || rcs_group_create::is_begun(conn, command_id)?
        || rcs_group_create::terminal_refusal(conn, command_id)?.is_some()
    {
        return Ok(false);
    }
    Ok(!rcs_group::send_reason(conn, command_id)?.is_some_and(|reason| reason.message_not_sent()))
}

fn refuse(
    conn: &Connection,
    ctx: &Ctx,
    command_id: CommandId,
    rule: &RuleRef,
    now_ms: i64,
    settlement: &mut Settlement,
) -> Result<(), Error> {
    if !refusal_may_settle(conn, ctx, command_id)?
        || !mark_once(conn, command_id, "refused", now_ms)?
    {
        return Ok(());
    }
    retire_never_attempted(conn, ctx, command_id)?;
    settlement.retired = true;
    settlement.refused += 1;
    bump(conn, rule, utc_day(now_ms), Counter::Refused)?;
    if rule.records_match && publish(conn, ctx, rule, "refused", command_id, now_ms)? {
        settlement.published += 1;
    }
    Ok(())
}

fn hold(
    conn: &Connection,
    ctx: &Ctx,
    command_id: CommandId,
    rule: &RuleRef,
    now_ms: i64,
    settlement: &mut Settlement,
) -> Result<(), Error> {
    if !mark_once(conn, command_id, "held", now_ms)? {
        return Ok(());
    }
    settlement.held += 1;
    bump(conn, rule, utc_day(now_ms), Counter::Held)?;
    if rule.records_match && publish(conn, ctx, rule, "held", command_id, now_ms)? {
        settlement.published += 1;
    }
    Ok(())
}

fn publish(
    conn: &Connection,
    ctx: &Ctx,
    rule: &RuleRef,
    outcome: &str,
    command_id: CommandId,
    now_ms: i64,
) -> Result<bool, Error> {
    publish_match(
        conn,
        ctx,
        MatchSpec {
            rule,
            trigger: "sendDispatch",
            outcomes: vec![outcome.to_owned()],
            subject: Subject::Command(command_id),
        },
        now_ms,
    )
}

/// Retires a refused command as never sent. A command with unattempted RCS media rows goes through
/// the media retirement that epoch activation uses; the others get one `FailedBeforeSubmission`.
pub(crate) fn retire_never_attempted(
    conn: &Connection,
    ctx: &Ctx,
    command_id: CommandId,
) -> Result<(), Error> {
    retire_never_attempted_command(conn, ctx, command_id, true)
}

pub(crate) fn retire_never_attempted_command(
    conn: &Connection,
    ctx: &Ctx,
    command_id: CommandId,
    emit_text_status: bool,
) -> Result<(), Error> {
    let has_media: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM rcs_media_send_ledger WHERE command_id=?)",
        [command_id.to_string()],
        |row| row.get(0),
    )?;
    if has_media {
        return retire_rcs_media_commands(conn, ctx, &[command_id.to_string()]);
    }
    conn.execute(
        "UPDATE command_ledger SET retired=1 WHERE command_id=?",
        [command_id.to_string()],
    )?;
    if emit_text_status {
        emit_status(conn, ctx, command_id, SendState::FailedBeforeSubmission)?;
    }
    Ok(())
}
