//! Fixed vocabulary of phone rules that desktop plugins configure and the gateway
//! phone's Rust core validates and evaluates. The phone's core is the only evaluator;
//! no plugin code runs here.

mod matcher;
mod model;
mod validate;

/// Maximum rules in one rule set.
pub const MAX_RULES: usize = 32;
/// Maximum conditions in one rule.
pub const MAX_CONDITIONS: usize = 4;
/// Maximum actions in one rule.
pub const MAX_ACTIONS: usize = 4;
/// Maximum entries in one `address` condition.
pub const MAX_ADDRESSES: usize = 200;
/// Maximum characters in one address entry.
pub const MAX_ADDRESS_CHARS: usize = 64;
/// Maximum entries in one `bodyContains` condition.
pub const MAX_PHRASES: usize = 16;
/// Minimum characters in one body phrase, after trimming.
pub const MIN_PHRASE_CHARS: usize = 2;
/// Maximum characters in one body phrase, after trimming.
pub const MAX_PHRASE_CHARS: usize = 120;
/// Maximum serialized size of a rule set in bytes.
pub const MAX_RULE_SET_BYTES: usize = 32_768;
/// Longest window a `holdSend` rule may use, in minutes.
pub const MAX_HOLD_WINDOW_MINUTES: u16 = 300;
/// Leading body characters that `bodyContains` examines.
pub const MATCH_BODY_CHARS: usize = 4_000;

pub use matcher::{LocalTime, MessageFacts, PhoneFacts, local_time, rule_matches};
pub use model::{Action, Condition, Rule, RuleSet, RuleTransport, Trigger, Weekday};
pub use validate::{RuleError, normalize_address, validate_rule_set};
