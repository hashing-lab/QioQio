mod cli;
mod plugin;
pub mod surface_seed;
mod tools;

#[cfg(test)]
mod tests;

pub use plugin::{ExactSearchConfig, ExactSearchPlugin, PLUGIN_ID};
pub use surface_seed::{
    CodeLanguage, CodeSurfaceCandidate, DEFAULT_SEED_MAX_FILES, DIFF_HUNK_PRIORITY,
    DiffSeedReport, SeedCodeSurfacesReport, SeedCodeSurfacesTool, SeedDiffSurfacesTool,
    scan_code_surfaces, scan_code_surfaces_relative_to, seed_code_surfaces,
    seed_code_surfaces_via_sink, seed_code_surfaces_via_sink_relative, seed_diff_surfaces,
};
pub use tools::{AstGrepTool, AuditedRgTool};
