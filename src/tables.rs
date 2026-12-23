/// AGW migration ledgers — owned by the target's prior bootstrap; never copied.
pub fn is_app_table(name: &str) -> bool {
    if name.starts_with("sqlite_") {
        return false;
    }
    if name.starts_with("_agentgateway_") && name.ends_with("_migrations") {
        return false;
    }
    true
}
