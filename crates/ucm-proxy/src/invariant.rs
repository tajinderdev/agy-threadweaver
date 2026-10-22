pub const SOURCE_READ_TOOLS: &[&str] = &[
    "read_file",
    "view_file",
    "read",
    "Read",
    "cat",
    "git_diff",
    "git diff",
    "get_code_snippet",
    "search_code",
];

pub fn is_source_read_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_lowercase();
    SOURCE_READ_TOOLS
        .iter()
        .any(|&t| t.to_lowercase() == lower || lower.contains(t))
}

/// Verbatim Source File Safety Invariant Validator:
/// Source code file observations must NEVER be sliced or truncated line-by-line.
/// They must either remain 100% verbatim, or be pruned as a complete unit and
/// replaced with a canonical 'ucm://ref/<hash>' reference.
pub fn validate_observation_pruning(
    tool_name: &str,
    original_content: &str,
    transformed_content: &str,
) -> Result<(), &'static str> {
    if !is_source_read_tool(tool_name) {
        return Ok(());
    }

    // If content is unmodified, invariant holds
    if original_content == transformed_content {
        return Ok(());
    }

    // If transformed, it must strictly be a canonical ucm://ref/<hash> reference
    let trimmed = transformed_content.trim();
    if trimmed.starts_with("ucm://ref/") {
        Ok(())
    } else {
        Err("Verbatim Source File Invariant Violation: Source code observation was partially modified or line-truncated instead of full unit replacement with ucm://ref/<hash>")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_invariant_validation() {
        let code = "fn main() {\n    println!(\"Hello\");\n}\n";

        // 1. Unmodified is always valid
        assert!(validate_observation_pruning("view_file", code, code).is_ok());

        // 2. Full unit replacement with ucm://ref/<hash> is valid
        assert!(validate_observation_pruning("view_file", code, "ucm://ref/abcdef123456").is_ok());

        // 3. Partial line deletion or truncation is an INVARIANT VIOLATION
        let truncated = "fn main() {\n    // truncated...\n";
        assert!(validate_observation_pruning("view_file", code, truncated).is_err());
        assert!(validate_observation_pruning("cat", code, truncated).is_err());
        assert!(validate_observation_pruning("git_diff", code, truncated).is_err());

        // 4. Non-source tools (e.g. bash echo) are relaxed
        assert!(validate_observation_pruning("echo", "long log...", "short log...").is_ok());
    }
}
