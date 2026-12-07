//! Security acceptance checks for the plugin host (spec §6, Program 1). Each check names the
//! item it covers. Tests that need a window, the vault or a live session live elsewhere; the
//! table in the lane write-back maps every item to its test.

mod broker_fetch;
mod capabilities;
mod external_package;
mod host_responsiveness;
mod hostile_trees;
mod no_html_sink;
mod phone_rules;
mod resolver_policy;
