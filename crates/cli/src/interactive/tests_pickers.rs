use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use qioqio_profiles::{CliOverrides, load_effective_profile_with_user};
use serde_json::json;

use crate::auth::scanner::ScannerEnv;
use crate::auth::store::load_credentials;
use crate::i18n::Locale;
use crate::interactive::controller::{
    ControllerConfig, ControllerEvent, InteractiveSessionController,
};
use crate::interactive::onboarding::{OnboardingSession, SetupStep, TuiSetupEvent};
use crate::wiring::resolve_profiles_dir;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(1);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "qioqio_pickers_{prefix}_{}_{n}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn write(&self, rel: &str, content: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(&p, content).expect("write");
        p
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
}

#[tokio::test(flavor = "multi_thread")]
async fn model_switch_with_import_agent_auto_imports_pi_api_key_and_updates_profile() {
    let dir = TempDirGuard::new("model_pi_import");
    let qhome = dir.path().join(".qioqio");
    fs::create_dir_all(&qhome).unwrap();

    let pi_dir = dir.path().join("pi_home");
    fs::create_dir_all(pi_dir.join(".pi/agent")).unwrap();
    fs::write(
        pi_dir.join(".pi/agent/models.json"),
        r#"{
          "providers": {
            "openrouter": {
              "baseUrl": "https://or-pi.example.invalid/api/v1",
              "api": "openai-completions",
              "apiKey": "sk-or-autoimport-pi-4242",
              "models": [{"id": "qwen/qwen3-coder-plus"}]
            }
          }
        }"#,
    )
    .unwrap();
    let pi_env = ScannerEnv::with_home(&pi_dir);
    let added = crate::interactive::controller_settings::auto_import_agent_credential(
        &qhome,
        "openrouter",
        "qwen/qwen3-coder-plus",
        true,
        &pi_env,
    );
    assert_eq!(added, vec!["sk-or-autoimport-pi-4242".to_owned()]);
    let saved_creds = load_credentials(&qhome).unwrap();
    let or_entry = saved_creds
        .providers
        .get("openrouter")
        .expect("openrouter credential imported");
    assert_eq!(or_entry.api_key.as_deref(), Some("sk-or-autoimport-pi-4242"));
    assert_eq!(
        or_entry.base_url.as_deref(),
        Some("https://or-pi.example.invalid/api/v1")
    );
    assert_eq!(or_entry.adapter_kind.as_deref(), Some("openai"));
    assert_eq!(or_entry.model.as_deref(), Some("qwen/qwen3-coder-plus"));

    let mock_path = dir.write(
        "mock.json",
        &serde_json::to_string_pretty(&json!({ "roles": { "worker": [{ "type": "text", "content": "ok" }] } }))
            .unwrap(),
    );
    let profiles_dir = resolve_profiles_dir(None);
    let local_overlay =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/overlay_local_dev.toml");
    let (profile, _) = load_effective_profile_with_user(
        &profiles_dir,
        None,
        None,
        Some("software-dev"),
        &[local_overlay],
        Some(&CliOverrides::default()),
    )
    .unwrap();
    let (ctrl, mut ev_rx, _) = InteractiveSessionController::spawn(ControllerConfig {
        profile,
        workdir: dir.path().to_path_buf(),
        session_dir: Some(dir.path().join("sess")),
        resume: None,
        initial_prompt: None,
        mock_script: Some(mock_path),
        run_stop_without_writes: true,
        locale: Locale::EnUs,
        qioqio_home: Some(qhome.clone()),
    })
    .await
    .unwrap();

    ctrl.submit_input("/model deepseek-reasoner --provider deepseek")
        .await
        .unwrap();

    let mut noticed = String::new();
    while let Ok(Some(ev)) =
        tokio::time::timeout(std::time::Duration::from_secs(2), ev_rx.recv()).await
    {
        if let ControllerEvent::SystemNotice(msg) = ev
            && msg.contains("deepseek-reasoner")
        {
            noticed = msg;
            break;
        }
    }
    assert!(noticed.contains("deepseek-reasoner"), "noticed={noticed}");
    let _ = ctrl.shutdown().await;
}

#[test]
fn onboarding_tui_keyboard_nav_imports_pi_and_filters_models_without_typing_full_name() {
    let dir = TempDirGuard::new("onboard_tui_nav");
    let qhome = dir.path().join(".qioqio");
    dir.write(
        ".pi/agent/models.json",
        r#"{
          "providers": {
            "openrouter": {
              "baseUrl": "https://openrouter.ai/api/v1",
              "api": "openai-completions",
              "apiKey": "sk-or-wizard-key-7788",
              "models": [{"id": "pi-custom-coder-xl"}, {"id": "other-model"}]
            }
          }
        }"#,
    );
    let env = ScannerEnv::with_home(dir.path());
    let mut sess = OnboardingSession::new(Locale::EnUs, qhome.clone(), &env);
    assert_eq!(sess.step, SetupStep::Step1Language);

    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(sess.step, SetupStep::Step2Credentials);

    sess.handle_tui_key(key(KeyCode::Down)).unwrap();
    sess.handle_tui_key(key(KeyCode::Up)).unwrap();
    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert!(matches!(sess.step, SetupStep::Step2PickAction(_)));

    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(sess.step, SetupStep::Step3Model);

    for ch in "coder-xl".chars() {
        sess.handle_tui_key(key(KeyCode::Char(ch))).unwrap();
    }
    let filtered = sess.filtered_options();
    assert_eq!(filtered[0].token, "pi-custom-coder-xl");
    sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    assert_eq!(sess.step, SetupStep::Step4Scenario);

    let ev = sess.handle_tui_key(key(KeyCode::Enter)).unwrap();
    let res = match ev {
        TuiSetupEvent::Completed(res) => res,
        _ => panic!("expected Completed after Step 4 Enter"),
    };
    assert_eq!(res.chosen_provider.as_deref(), Some("openrouter"));
    assert_eq!(res.chosen_model.as_deref(), Some("pi-custom-coder-xl"));

    let creds = load_credentials(&qhome).unwrap();
    let entry = creds.providers.get("openrouter").expect("imported openrouter");
    assert_eq!(entry.api_key.as_deref(), Some("sk-or-wizard-key-7788"));
    assert_eq!(entry.model.as_deref(), Some("pi-custom-coder-xl"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(qhome.join("credentials.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}
