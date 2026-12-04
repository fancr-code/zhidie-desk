//! One-time connection links (第十一版). See the one-time-link contract in ADMIN_API.md.
//! Placeholder: redemption and the grant table land in the next commit; until then no
//! grant exists, so callers fall back to the login token.

/// Short-lived relay grant ("zg1.…") for `peer`, issued by the platform when a one-time
/// link was redeemed for exactly that peer. Never persisted or logged.
pub fn relay_grant(_peer: &str) -> Option<String> {
    None
}
