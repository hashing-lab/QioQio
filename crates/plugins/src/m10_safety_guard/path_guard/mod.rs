mod ai_ignore;
mod canonicalize;
mod checks;
mod search_filter;

pub use ai_ignore::{
    AI_IGNORE_FILES, AiIgnoreRules, build_sensitive_globset, default_sensitive_file_globs,
};
pub use canonicalize::canonicalize_with_nonexistent_tail;
pub use checks::{
    HighRiskPathTarget, OutOfScopeReadTarget, PathGuardInspection, READ_SCOPE_APPROVAL_PREFIX,
    STRUCTURED_FILE_TOOLS, WRITE_FILE_TOOLS, check_structured_tool_paths,
    check_structured_tool_paths_with_options, extract_structured_tool_paths,
    inspect_structured_tool_paths_detailed, inspect_structured_tool_paths_with_options,
    parse_read_scope_approval_question,
};
pub use search_filter::{filter_search_output_ai_ignore, filter_search_output_ai_ignore_with_args};
