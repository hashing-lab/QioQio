//! Headless GPUI UI audit & E2E regression suite for the Antigravity × Codex
//! Composer Top Context Shelf, unified Branch & Worktree Switcher, and unified
//! `~/.qioqio/worktrees/<repo>/<branch>` storage architecture.

mod ui_harness;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use gpui_kit::{AppContext as _, TestAppContext, px, size};

use qioqio_desktop::domain::{PresetId, WorkspaceStrategy};
use qioqio_desktop::infra::git::{detect_git_branch, git_list_worktrees, paths_refer_to_same_dir};
use qioqio_desktop::state::{PrimaryMode, SettingsTab};

use ui_harness::UiDriver;

fn init_temp_git_repo(dir: &Path, extra_branches: &[&str]) {
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .expect("spawn git");
        assert!(status.success(), "git {args:?} failed in {}", dir.display());
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@qioqio.local"]);
    run(&["config", "user.name", "QioQio Test"]);
    std::fs::write(dir.join("README.md"), "# Demo Repo\n").expect("write README");
    run(&["add", "README.md"]);
    run(&["commit", "-m", "chore: init"]);
    for br in extra_branches {
        run(&["branch", br]);
    }
}

#[gpui_kit::test]
fn ui_top_shelf_replaces_legacy_bottom_strip_and_respects_compact_bounds(
    cx: &mut TestAppContext,
) {
    // 1. Standard 1360x900 viewport
    let ui = UiDriver::launch_empty_thread(cx);
    ui.assert_absent(cx, "strip-ws-toggle");
    ui.assert_absent(cx, "hdr-branch-badge");
    ui.assert_visible(cx, "cmp-unified-tray");
    ui.assert_visible(cx, "cmp-workspace-shelf");
    ui.assert_visible(cx, "cmp-env-trigger");
    ui.assert_visible(cx, "cmp-project-trigger");
    ui.assert_visible(cx, "cmp-branch-badge");
    ui.assert_visible(cx, "cmp-git-actions-btn");
    ui.assert_visible(cx, "cmp-card");

    let shelf_b = ui.bounds(cx, "cmp-workspace-shelf");
    let card_b = ui.bounds(cx, "cmp-card");
    let tray_b = ui.bounds(cx, "cmp-unified-tray");
    let shelf_bottom = f32::from(shelf_b.origin.y + shelf_b.size.height);
    let card_top = f32::from(card_b.origin.y);
    assert!(
        shelf_bottom <= card_top + 4.0,
        "top context shelf (bottom={shelf_bottom:.1}) must sit cleanly above cmp-card (top={card_top:.1})"
    );
    assert!(
        f32::from(shelf_b.origin.x) > f32::from(card_b.origin.x) + 8.0
            && f32::from(shelf_b.origin.x + shelf_b.size.width)
                < f32::from(card_b.origin.x + card_b.size.width) - 8.0,
        "stepped top context shelf must be horizontally inset inside cmp-card bounds"
    );
    assert!(
        f32::from(tray_b.origin.x + tray_b.size.width) <= 1360.5,
        "unified tray must not overflow standard viewport"
    );

    // Quick `...` button opens full GitModal
    ui.click(cx, "cmp-git-actions-btn");
    assert!(ui.store_read(cx, |s| s.git_modal_open));
    ui.assert_visible(cx, "git-modal-close");
    ui.click(cx, "git-modal-close");
    assert!(!ui.store_read(cx, |s| s.git_modal_open));

    // 2. Once the conversation starts, Top Context Shelf MUST disappear & lock mid-session
    // switching, while Branch / Worktree info moves cleanly into the floating Summary Panel.
    let started_project_id = ui.store_read(cx, |s| {
        s.active_thread().expect("active thread").project_id.clone()
    });
    let other_project_id = ui.store_read(cx, |s| {
        s.projects
            .iter()
            .find(|p| p.id != started_project_id)
            .map(|p| p.id.clone())
    });
    ui.seed_completed_turn(
        cx,
        "Verify top shelf hides after first message",
        "Shelf hidden and branch moved to Summary Panel.",
    );
    ui.render(cx);
    ui.assert_absent(cx, "cmp-workspace-shelf");
    ui.assert_absent(cx, "cmp-env-trigger");
    ui.assert_absent(cx, "cmp-project-trigger");
    ui.assert_absent(cx, "cmp-branch-badge");
    ui.assert_absent(cx, "cmp-git-actions-btn");
    ui.assert_visible(cx, "thread-summary-card");
    ui.assert_visible(cx, "summary-branch-row");

    // Mid-session project switch call must be ignored (workspace binding is locked)
    if let Some(other_pid) = other_project_id {
        ui.store_update(cx, |s| s.switch_active_thread_project(&other_pid));
        ui.render(cx);
        assert_eq!(
            ui.store_read(cx, |s| s.active_thread().unwrap().project_id.clone()),
            started_project_id,
            "started conversation must not allow mid-session project switching"
        );
    }

    // Folding Summary Panel to Pill preserves branch indicator inside the compact pill
    ui.click(cx, "summary-fold-pill");
    ui.assert_visible(cx, "thread-summary-pill");
    ui.assert_visible(cx, "summary-pill-branch");
    ui.click(cx, "thread-summary-pill");
    ui.assert_visible(cx, "summary-branch-row");

    // Clicking summary-branch-row opens GitModal without mid-session branch switcher chips
    ui.click(cx, "summary-branch-row");
    assert!(ui.store_read(cx, |s| s.git_modal_open));
    ui.assert_visible(cx, "git-modal-close");
    ui.click(cx, "git-modal-close");

    // 3. Compact 1024x680 viewport at maximum 20px UI font size on a NEW (empty) thread:
    // zero horizontal overflow on the Top Context Shelf.
    let compact = UiDriver::launch_with_size(cx, size(px(1024.0), px(680.0)));
    compact.store_update(cx, |s| {
        s.apply_preset(PresetId::IdleWorkspace);
        s.create_thread(None, Some("Compact Empty".into()));
        s.set_ui_font_size(20.0);
    });
    compact.render(cx);
    compact.assert_visible(cx, "cmp-workspace-shelf");
    compact.assert_visible(cx, "cmp-branch-badge");
    compact.assert_visible(cx, "cmp-git-actions-btn");
    let compact_shelf = compact.bounds(cx, "cmp-workspace-shelf");
    let compact_git = compact.bounds(cx, "cmp-git-actions-btn");
    assert!(
        f32::from(compact_shelf.origin.x + compact_shelf.size.width) <= 1024.5,
        "compact shelf must not overflow 1024px viewport"
    );
    assert!(
        f32::from(compact_git.origin.x + compact_git.size.width) <= 1024.5,
        "compact git actions button must remain inside 1024px viewport"
    );
}

#[gpui_kit::test]
fn ui_branch_switcher_search_create_checkout_and_worktree_lifecycle(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("demo-harness");
    let wt_root = tmp.path().join("qioqio-worktrees");
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    init_temp_git_repo(&repo, &["feat/existing"]);

    let ui = UiDriver::launch_live_workdir(cx, &repo);
    ui.store_update(cx, |s| {
        s.set_worktree_root_dir(Some(wt_root.to_string_lossy().into_owned()));
    });
    ui.render(cx);

    // 1. New thread must default to real Local strategy (never a fabricated .worktrees path)
    let initial_strategy = ui.store_read(cx, |s| {
        s.active_thread()
            .expect("active thread")
            .workspace_strategy
            .clone()
    });
    assert_eq!(
        initial_strategy,
        WorkspaceStrategy::Local,
        "new threads must default to real Local checkout"
    );

    // 2. Open unified Branch & Worktree Switcher popover
    ui.click(cx, "cmp-branch-badge");
    assert!(ui.store_read(cx, |s| s.branch_switcher_open));
    ui.assert_visible(cx, "cmp-branch-switcher-panel");
    ui.assert_visible(cx, "cmp-branch-search-input");
    ui.assert_absent(cx, "cmp-wt-create-new");

    // Wait for initial live git refresh so branches are populated
    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |s| {
            s.git_branches.iter().any(|b| b == "feat/existing")
        }),
        "switcher must populate live local Git branches"
    );

    // 3. Search a new branch name -> one-click `+ Create & checkout "feat/switcher-ui"`
    let shell = ui.shell.clone();
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let inp = shell.read(cx).branch_search_input();
        inp.update(cx, |i, cx| {
            i.set_value("feat/switcher-ui", window, cx);
        });
    })
    .expect("set branch search query");
    ui.render(cx);
    ui.assert_visible(cx, "cmp-branch-quick-create");
    ui.click(cx, "cmp-branch-quick-create");

    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |_| {
            detect_git_branch(&repo).as_deref() == Some("feat/switcher-ui")
        }),
        "clicking quick-create must execute real `git checkout -b feat/switcher-ui`"
    );

    // Switch back to `main` via search & row click
    ui.click(cx, "cmp-branch-badge");
    ui.assert_visible(cx, "cmp-branch-switcher-panel");
    cx.update_window(ui.handle.into(), |_, window, cx| {
        let inp = shell.read(cx).branch_search_input();
        inp.update(cx, |i, cx| {
            i.set_value("main", window, cx);
        });
    })
    .expect("filter main");
    ui.render(cx);
    ui.click(cx, "cmp-branch-item-0");
    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |_| {
            detect_git_branch(&repo).as_deref() == Some("main")
        }),
        "clicking filtered branch item must switch repo back to main"
    );

    // 4. Create isolated Worktree from the separate execution-location control.
    ui.click(cx, "cmp-env-trigger");
    ui.assert_visible(cx, "cmp-wt-create-new");
    ui.click(cx, "cmp-wt-create-new");
    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |s| {
            s.active_thread()
                .is_some_and(|t| t.workspace_strategy.is_worktree())
                && s.git_worktrees.len() >= 2
        }),
        "Work in a New Worktree must create a real external worktree and refresh git_worktrees"
    );

    let (wt_branch, wt_path_str) = ui.store_read(cx, |s| match &s
        .active_thread()
        .expect("thread")
        .workspace_strategy
    {
        WorkspaceStrategy::Worktree { branch, path } => (branch.clone(), path.clone()),
        WorkspaceStrategy::Local => panic!("expected Worktree strategy"),
    });
    let wt_path = std::path::PathBuf::from(&wt_path_str);
    assert!(wt_path.is_dir(), "created worktree must exist on disk");
    assert!(
        wt_path.starts_with(&wt_root),
        "worktree {} must live inside canonical worktree_root_dir {}",
        wt_path.display(),
        wt_root.display()
    );
    assert!(
        !wt_path.starts_with(&repo),
        "worktree must never pollute the main repository directory"
    );
    assert_eq!(
        detect_git_branch(&repo).as_deref(),
        Some("main"),
        "main repository checkout must stay untouched on main"
    );

    // 5. Reopen switcher while in Worktree: Active Worktree bar & Previous Worktrees must appear
    ui.click(cx, "cmp-branch-badge");
    ui.assert_visible(cx, "cmp-wt-active-bar");
    ui.assert_visible(cx, "cmp-wt-switch-local");
    ui.assert_visible(cx, "cmp-wt-merge");
    ui.assert_visible(cx, "cmp-wt-remove-active");
    ui.assert_visible(cx, "cmp-wt-previous-header");
    ui.assert_visible(cx, "cmp-wt-item-0");

    // 6. Switch back to main checkout without deleting disk worktree
    ui.click(cx, "cmp-wt-switch-local");
    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |s| {
            s.active_thread()
                .is_some_and(|t| !t.workspace_strategy.is_worktree())
        }),
        "Main checkout button must switch thread back to Local"
    );
    assert!(wt_path.is_dir(), "switching back to Local must keep disk worktree intact");

    // 7. Reopen switcher & click the worktree branch (or Previous Worktree row) to re-attach cleanly
    ui.click(cx, "cmp-branch-badge");
    ui.assert_visible(cx, "cmp-wt-item-0");
    ui.click(cx, "cmp-wt-item-0");
    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |s| {
            matches!(
                s.active_thread().map(|t| &t.workspace_strategy),
                Some(WorkspaceStrategy::Worktree { branch, path })
                    if branch == &wt_branch && paths_refer_to_same_dir(Path::new(path), &wt_path)
            )
        }),
        "clicking Previous Worktree row must re-attach the thread"
    );

    // 8. Delete the worktree via inline trash icon (`cmp-wt-rm-0`)
    ui.click(cx, "cmp-branch-badge");
    ui.assert_visible(cx, "cmp-wt-rm-0");
    ui.click(cx, "cmp-wt-rm-0");
    assert!(
        ui.wait_until(cx, Duration::from_secs(5), |s| {
            s.git_worktrees.len() == 1
                && s.active_thread()
                    .is_some_and(|t| !t.workspace_strategy.is_worktree())
        }),
        "removing worktree must delete it from disk, prune list, and reset thread to Local"
    );
    assert!(
        !wt_path.exists(),
        "removed worktree directory must no longer exist on disk"
    );
    assert_eq!(git_list_worktrees(&repo).len(), 1);
}

#[gpui_kit::test]
fn ui_project_switcher_and_settings_worktree_root_config(cx: &mut TestAppContext) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo_a = tmp.path().join("alpha-repo");
    let repo_b = tmp.path().join("beta-repo");
    let custom_wt_root = tmp.path().join("my-custom-wt-root");
    std::fs::create_dir_all(&repo_a).unwrap();
    std::fs::create_dir_all(&repo_b).unwrap();
    init_temp_git_repo(&repo_a, &[]);
    init_temp_git_repo(&repo_b, &[]);

    let ui = UiDriver::launch_live_workdir(cx, &repo_a);
    ui.store_update(cx, |s| {
        s.add_project_from_path(&repo_b);
    });
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.active_project().map(|p| p.name.clone())),
        Some("beta-repo".to_string())
    );

    // Switch project back to alpha-repo using the Top Context Shelf Project Switcher
    ui.click(cx, "cmp-project-trigger");
    ui.assert_visible(cx, "cmp-project-panel");
    let alpha_idx = ui.store_read(cx, |s| {
        s.projects
            .iter()
            .position(|p| p.name == "alpha-repo")
            .expect("alpha-repo index")
    });
    ui.click(cx, format!("cmp-proj-item-{alpha_idx}"));
    ui.render(cx);
    assert_eq!(
        ui.store_read(cx, |s| s.active_project().map(|p| p.name.clone())),
        Some("alpha-repo".to_string())
    );
    assert!(!ui.store_read(cx, |s| s.project_switcher_open));

    // Verify Settings -> Workspace exposes Worktree storage directory + Reset flow
    ui.store_update(cx, |s| {
        s.primary_mode = PrimaryMode::Settings;
        s.settings_tab = SettingsTab::GitWorktrees;
    });
    ui.render(cx);
    ui.assert_visible(cx, "set-wt-root-row");
    ui.assert_visible(cx, "set-wt-root-path");
    ui.assert_visible(cx, "set-wt-root-pick");
    ui.assert_absent(cx, "set-wt-root-reset");

    ui.store_update(cx, |s| {
        s.set_worktree_root_dir(Some(custom_wt_root.to_string_lossy().into_owned()));
    });
    ui.render(cx);
    ui.assert_visible(cx, "set-wt-root-reset");
    ui.click(cx, "set-wt-root-reset");
    ui.render(cx);
    assert_eq!(ui.store_read(cx, |s| s.config.worktree_root_dir.clone()), None);
    ui.assert_absent(cx, "set-wt-root-reset");

    // Verify phantom legacy `.worktrees/<slug>` thread heals back to Local while real worktree stays intact
    let real_wt_dir = tmp.path().join("real-wt-dir");
    std::fs::create_dir_all(&real_wt_dir).unwrap();
    let healed_count = ui.store_update(cx, |s| {
        if let Some(t) = s.threads.get_mut(0) {
            t.workspace_strategy = WorkspaceStrategy::Worktree {
                branch: "qioqio/ghost123".into(),
                path: ".worktrees/ghost123".into(),
            };
        }
        if let Some(t) = s.threads.get_mut(1) {
            t.workspace_strategy = WorkspaceStrategy::Worktree {
                branch: "qioqio/real-wt".into(),
                path: real_wt_dir.display().to_string(),
            };
        }
        s.reconcile_phantom_legacy_worktrees()
    });
    assert!(healed_count >= 1, "expected phantom .worktrees/ghost123 to heal");
    assert_eq!(
        ui.store_read(cx, |s| s.threads[0].workspace_strategy.clone()),
        WorkspaceStrategy::Local
    );
    assert!(ui.store_read(cx, |s| s.threads[1].workspace_strategy.is_worktree()));
}
