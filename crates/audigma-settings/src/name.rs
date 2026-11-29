//! The rule for user-chosen names that end up on the command line and in file and pipe names.

/// Returns true for `[A-Za-z0-9_-]{1,32}`: a name valid on the CLI, in file names and in pipe
/// names (daemon instances, and other user-named config entries). The ASCII-only alphabet is
/// safe in every one of those places, and 32 bytes is short enough for `sun_path` limits.
pub fn is_valid_instance_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::is_valid_instance_name;

    #[test]
    fn name_rule_boundaries() {
        assert!(!is_valid_instance_name(""));
        assert!(is_valid_instance_name(&"a".repeat(32)));
        assert!(!is_valid_instance_name(&"a".repeat(33)));
        assert!(is_valid_instance_name("Az09_-"));
        for bad in ["a.b", "a b", "é", "a/b"] {
            assert!(!is_valid_instance_name(bad), "{bad:?}");
        }
    }
}
