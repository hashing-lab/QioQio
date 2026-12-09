mod cli;
mod plugin;
pub mod surface_seed;
mod tools;

#[cfg(test)]
mod tests;

pub use plugin::{ExactSearchConfig, ExactSearchPlugin, PLUGIN_ID};
pub use surface_seed::{
    CodeSurfaceCandidate, DEFAULT_SEED_MAX_FILES, SeedCodeSurfacesReport, SeedCodeSurfacesTool,
    scan_code_surfaces, seed_code_surfaces,
};
pub use tools::{AstGrepTool, AuditedRgTool};
