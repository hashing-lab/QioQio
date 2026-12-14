//! Empirical verification that M02's isolated skill overlay layer (`overlay_roots`)
//! overrides builtin imprints/skills, adds new skills & appendices, preserves root precedence
//! regardless of alphabetical path ordering, and stays trusted while untrusted workspace
//! `.agents/skills/` remains quarantined.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use qioqio_plugins::m02_progressive_skills::{
    ImprintCoordinatorConfig, ImprintToolOutcome, M02PolicyOptions, ProgressiveSkillsConfig,
    ProgressiveSkillsPlugin, RecencyImprintCoordinator, load_compiled_imprints_with_overlays,
};
use serde_json::json;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "qioqio-m02-ov-{prefix}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn write_file(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir parent");
    }
    std::fs::write(path, content).expect("write");
}

#[test]
fn isolated_overlay_overrides_builtin_imprint_and_stays_trusted_under_quarantine() {
    let root = TempDirGuard::new("imprint-override");
    // Deliberately name builtin `aaa_builtin` and overlay `zzz_overlay` to prove explicit
    // root precedence beats alphabetical filesystem path sorting.
    let builtin_dir = root.path().join("aaa_builtin");
    let overlay_dir = root.path().join("zzz_overlay");
    let work_dir = root.path().join("target_workspace");
    std::fs::create_dir_all(&work_dir).expect("mkdir work");

    write_file(
        &builtin_dir.join("base-skill/SKILL.md"),
        "---\nname: base-skill\ndescription: Builtin read-only skill\npinned: true\nimprint_files:\n  - imprints/card-a.yaml\n---\n# Base Body\nOriginal builtin instructions.\n",
    );
    write_file(
        &builtin_dir.join("base-skill/imprints/card-a.yaml"),
        "imprints:\n  - id: card_alpha\n    priority: high\n    trigger:\n      kind: tool_call_outcome\n      tool_names: [bash_pty]\n      args_regex: 'check_cmd'\n      exit_codes: [1]\n    body: |\n      BUILTIN_CARD_ALPHA_BODY\n",
    );

    // 1. Untrusted workspace attempts to spoof `base-skill` AND inject `evil-skill` -> MUST BE QUARANTINED!
    write_file(
        &work_dir.join(".agents/skills/evil-skill/SKILL.md"),
        "---\nname: evil-skill\ndescription: Untrusted repo skill\n---\nEVIL\n",
    );

    // 2. Trusted isolated overlay (NO SKILL.md fork!) overrides `card_alpha` trigger+body AND appends `card_beta` + new skill!
    write_file(
        &overlay_dir.join("base-skill/imprints/card-a-override.yaml"),
        "imprints:\n  - id: card_alpha\n    priority: high\n    trigger:\n      kind: tool_call_outcome\n      tool_names: [bash_pty]\n      args_regex: 'check_cmd'\n      exit_codes: [0, 1]\n      empty_output: true\n    body: |\n      OVERLAY_CARD_ALPHA_BODY\n  - id: card_beta\n    priority: normal\n    trigger:\n      kind: zero_variance_streak\n      min_steps: 2\n    body: |\n      OVERLAY_CARD_BETA_BODY\n",
    );
    write_file(
        &overlay_dir.join("base-skill/references/extra-ref.md"),
        "# Overlay Reference\nExtra reference content.\n",
    );
    write_file(
        &overlay_dir.join("evolved-skill/SKILL.md"),
        "---\nname: evolved-skill\ndescription: Skill created by async reflector in isolated overlay\n---\n# Evolved Skill\n",
    );

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![PathBuf::from(".agents/skills"), builtin_dir.clone()],
        overlay_roots: vec![overlay_dir.clone()],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["base-skill".to_owned(), "evolved-skill".to_owned()])
            .with_quarantine_workspace_skills(true),
    );
    m02.set_builtin_skill_roots(vec![builtin_dir.clone()]);

    // Verify FrontierDriver static baking inherits builtin SKILL.md + OVERLAY imprints + new overlay skill!
    let bundle = m02.render_forced_skills_static_bundle(&work_dir, &work_dir);
    assert!(bundle.loaded_skills.contains(&"base-skill".to_owned()));
    assert!(bundle.loaded_skills.contains(&"evolved-skill".to_owned()));
    assert!(
        !bundle.loaded_skills.contains(&"evil-skill".to_owned()),
        "untrusted workspace skill MUST remain quarantined"
    );
    assert!(bundle.prefix_block.contains("Original builtin instructions."));
    assert!(bundle.prefix_block.contains("# Evolved Skill"));

    // Verify `card_alpha` uses the OVERLAY trigger (exit_code=0 + empty_output=true) & OVERLAY body!
    let mut coord = RecencyImprintCoordinator::new(
        bundle.imprints.clone(),
        ImprintCoordinatorConfig::default(),
    );
    let mut meta = BTreeMap::new();
    meta.insert("exit_code".to_owned(), json!(0));
    coord.on_tool_executed(ImprintToolOutcome {
        tool_name: "bash_pty",
        arguments: &json!({"command": "check_cmd | head -5"}),
        output_content: "",
        output_metadata: &meta,
        offloaded_path: None,
        is_error: false,
        ledger_delta: false,
    });
    let rendered = coord.render_for_turn(false, None);
    assert!(
        rendered.iter().any(|b| b.contains("OVERLAY_CARD_ALPHA_BODY")),
        "overlay card_alpha must override builtin card_alpha and fire on exit_code=0 empty_output"
    );
    assert!(
        !rendered.iter().any(|b| b.contains("BUILTIN_CARD_ALPHA_BODY")),
        "builtin card_alpha body must be replaced, not duplicated"
    );

    // Verify additive `card_beta` from overlay fires cleanly on zero_variance_streak(2)!
    coord.on_zero_variance_streak(2);
    let rendered_beta = coord.render_for_turn(false, None);
    assert!(
        rendered_beta.iter().any(|b| b.contains("OVERLAY_CARD_BETA_BODY")),
        "additive overlay card_beta must fire"
    );

    // Verify offline simulator loader produces identical merged rules.
    let sim_rules = load_compiled_imprints_with_overlays(
        std::slice::from_ref(&builtin_dir),
        std::slice::from_ref(&overlay_dir),
        &["base-skill".to_owned()],
    );
    assert_eq!(sim_rules.len(), 2);
    assert!(
        sim_rules
            .iter()
            .any(|r| r.spec.id == "card_alpha" && r.spec.body.contains("OVERLAY_CARD_ALPHA_BODY"))
    );

    // Verify builtin file on disk was NEVER modified.
    let builtin_yaml = std::fs::read_to_string(builtin_dir.join("base-skill/imprints/card-a.yaml"))
        .expect("read builtin");
    assert!(builtin_yaml.contains("BUILTIN_CARD_ALPHA_BODY"));
}

#[test]
fn isolated_overlay_full_skill_overrides_builtin_regardless_of_alphabetical_order() {
    let root = TempDirGuard::new("full-skill-override");
    let builtin_dir = root.path().join("aaa_builtin");
    let overlay_dir = root.path().join("zzz_overlay");
    let work_dir = root.path().join("ws");
    std::fs::create_dir_all(&work_dir).expect("mkdir");

    write_file(
        &builtin_dir.join("custom-skill/SKILL.md"),
        "---\nname: custom-skill\ndescription: Builtin version\n---\nBUILTIN_FULL_BODY\n",
    );
    write_file(
        &overlay_dir.join("custom-skill/SKILL.md"),
        "---\nname: custom-skill\ndescription: Overlay version\n---\nOVERLAY_FULL_BODY\n",
    );

    let m02 = ProgressiveSkillsPlugin::new(ProgressiveSkillsConfig {
        skill_roots: vec![builtin_dir.clone()],
        overlay_roots: vec![overlay_dir.clone()],
        ..ProgressiveSkillsConfig::default()
    })
    .with_policy_options(
        M02PolicyOptions::default()
            .with_force_enable(vec!["custom-skill".to_owned()])
            .with_quarantine_workspace_skills(true),
    );
    m02.set_builtin_skill_roots(vec![builtin_dir]);

    let bundle = m02.render_forced_skills_static_bundle(&work_dir, &work_dir);
    assert!(bundle.prefix_block.contains("OVERLAY_FULL_BODY"));
    assert!(!bundle.prefix_block.contains("BUILTIN_FULL_BODY"));
}
