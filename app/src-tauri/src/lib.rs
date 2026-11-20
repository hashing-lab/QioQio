use serde::Serialize;

/// 展示用的应用信息：演示 tauri 命令调用 qioqio-core。
#[derive(Serialize)]
pub struct AppInfo {
    pub name: String,
    pub version: String,
    pub log_level: String,
    pub capture_loopback: bool,
}

#[tauri::command]
fn app_info() -> AppInfo {
    let config = qioqio_core::AppConfig::default();
    AppInfo {
        name: qioqio_core::APP_NAME.to_string(),
        version: qioqio_core::VERSION.to_string(),
        log_level: config.log_level.to_string(),
        capture_loopback: config.capture_loopback,
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![app_info])
        .setup(|app| {
            if cfg!(debug_assertions) {
                app.handle().plugin(
                    tauri_plugin_log::Builder::default()
                        .level(log::LevelFilter::Info)
                        .build(),
                )?;
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
