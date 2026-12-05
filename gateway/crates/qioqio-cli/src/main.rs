//! qioqio CLI：经 Control API（127.0.0.1 + Bearer token）操作 daemon。
//!
//! 退出码：0 成功 / 1 用法与本地失败 / 2 控制面不可达 / 3 API 错误。
//! JSON 输出到 stdout；错误信封原样透传（含 contractVersion）。
//! 本地路径（daemon 停止时可用）：`ca init` / `ca info`。
//!
//! 不 spawn python、不依赖 mitmdump、不控制 daemon 进程生命周期、不改
//! 真实系统代理。

use std::process::ExitCode;

use qioqio_gateway_cli::client::{ControlClient, Response};
use qioqio_gateway_cli::error::CliError;
use qioqio_gateway_cli::{ca, mcp, paths, recover, shim};
use serde_json::{Value, json};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("qioqio: {err}");
            ExitCode::from(err.exit_code())
        }
    }
}

/// 解析出的全局选项。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct GlobalOptions {
    /// `--port`。
    port: Option<u16>,
    /// `--home`（覆盖 QIOQIO_HOME 解析）。
    home: Option<std::path::PathBuf>,
    /// `--token`。
    token: Option<String>,
}

impl GlobalOptions {
    /// 从参数流解析（遇子命令参数停止）。
    ///
    /// # Errors
    /// 未知 flag / 非法值。
    fn parse(args: &[String]) -> Result<(Self, usize), CliError> {
        let mut options = Self::default();
        let mut index = 0;
        while index < args.len() {
            let arg = args[index].as_str();
            match arg {
                "--port" => {
                    let value = args
                        .get(index + 1)
                        .ok_or_else(|| CliError::Usage("--port requires a value".into()))?;
                    options.port = Some(value.parse().map_err(|_| {
                        CliError::Usage(format!("--port expects 1-65535, got {value}"))
                    })?);
                    index += 1;
                }
                "--home" => {
                    let value = args
                        .get(index + 1)
                        .ok_or_else(|| CliError::Usage("--home requires a value".into()))?;
                    options.home = Some(std::path::PathBuf::from(value));
                    index += 1;
                }
                "--token" => {
                    let value = args
                        .get(index + 1)
                        .ok_or_else(|| CliError::Usage("--token requires a value".into()))?;
                    options.token = Some(value.to_string());
                    index += 1;
                }
                _ => break,
            }
            index += 1;
        }
        Ok((options, index))
    }

    fn home(&self) -> std::path::PathBuf {
        self.home
            .clone()
            .map_or_else(paths::resolve_home, std::path::PathBuf::from)
    }

    fn client(&self) -> ControlClient {
        let target = paths::resolve_target(&self.home(), self.port, self.token.clone());
        ControlClient::new(target.port, target.token)
    }
}

fn run(args: &[String]) -> Result<ExitCode, CliError> {
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!(
            "{} {} (api-rev {})",
            qioqio_core::APP_NAME,
            qioqio_core::build_id(),
            qioqio_core::DAEMON_API_REVISION
        );
        return Ok(ExitCode::SUCCESS);
    }
    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        print_help();
        return Ok(ExitCode::SUCCESS);
    }
    let (options, consumed) = GlobalOptions::parse(args)?;
    let rest = &args[consumed..];
    let Some(command) = rest.first().map(String::as_str) else {
        print_help();
        return Ok(ExitCode::SUCCESS);
    };
    let command_args = &rest[1..];
    if command == "ca" {
        ca_command(command_args, &options)?;
        return Ok(ExitCode::SUCCESS);
    }
    if command == "recover" {
        recover_command(command_args, &options)?;
        return Ok(ExitCode::SUCCESS);
    }
    if command == "shim" {
        shim_command(command_args, &options)?;
        return Ok(ExitCode::SUCCESS);
    }
    if command == "launch" {
        let code = launch_command(command_args, &options)?;
        return Ok(ExitCode::from((code & 0xff) as u8));
    }
    let client = options.client();
    match command {
        "health" => print_json(client.call("GET", "/api/health", None)?)?,
        "status" => print_json(client.call("GET", "/api/status", None)?)?,
        "config" => config_command(command_args, &client)?,
        "settings" => settings_command(command_args, &client)?,
        "storage" => storage_command(command_args, &client)?,
        "requests" => requests_command(command_args, &client)?,
        "usage" => usage_command(command_args, &client)?,
        "providers" => print_json(client.call("GET", "/api/providers", None)?)?,
        "policy" => print_json(client.call("GET", "/api/policy", None)?)?,
        "ingress" => print_json(client.call("GET", "/api/ingress", None)?)?,
        "diagnostics" => diagnostics_command(command_args, &client)?,
        "dry-run" => dry_run_command(command_args, &client)?,
        "events" => events_command(command_args, &client)?,
        "mcp" => mcp_command(command_args, &client)?,
        "shutdown" => {
            let response = client.call("POST", "/api/shutdown", None)?;
            print_json(response)?;
        }
        other => {
            return Err(CliError::Usage(format!(
                "unknown command {other} (see qioqio --help)"
            )));
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn ca_command(args: &[String], options: &GlobalOptions) -> Result<(), CliError> {
    let home = options.home();
    let sub = args.first().map(String::as_str).unwrap_or("info");
    let store = qioqio_platform::CaStorePaths::under(home.join("runtime/router/state"));
    match sub {
        "init" => {
            ca::ensure_ca(&store)?;
            println!("CA ready: {}", store.cert_path().display());
            println!("note: 生成不等于信任；信任接入（Keychain）由后续阶段提供");
            Ok(())
        }
        "info" => {
            println!("{}", ca::describe(&store));
            Ok(())
        }
        other => Err(CliError::Usage(format!("unknown ca subcommand {other}"))),
    }
}

fn recover_command(args: &[String], options: &GlobalOptions) -> Result<(), CliError> {
    let mut status_only = false;
    let mut force = false;
    for arg in args {
        match arg.as_str() {
            "--status" => status_only = true,
            "--force" => force = true,
            "--json" => {}
            other => return Err(CliError::Usage(format!("unknown recover flag {other}"))),
        }
    }
    let home = options.home();
    if status_only {
        let info = recover::inspect_local_recovery(&home)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&info).map_err(|e| CliError::Local(e.to_string()))?
        );
        return Ok(());
    }
    let journal_path = recover::journal_path_for(&home);
    let backend = recover::resolve_scproxy_backend(&home)?;
    let ctx = qioqio_platform::SystemContext::real();
    let outcome = recover::run_local_recovery(&journal_path, backend, &ctx, force)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Local(e.to_string()))?
    );
    if outcome.status == "failed" || outcome.status == "owner_alive" {
        return Err(CliError::Local(format!(
            "recovery status={}: {}",
            outcome.status, outcome.reason
        )));
    }
    Ok(())
}

fn shim_command(args: &[String], options: &GlobalOptions) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    let rest = args.get(1..).unwrap_or(&[]);
    let mut shim_dir_override: Option<std::path::PathBuf> = None;
    let mut rc_file: Option<std::path::PathBuf> = None;
    let mut proxy_port_override: Option<u16> = None;
    let mut tools: Vec<String> = Vec::new();
    let mut index = 0;
    while index < rest.len() {
        match rest[index].as_str() {
            "--dir" => {
                shim_dir_override = Some(std::path::PathBuf::from(string_arg(rest, index)?));
                index += 1;
            }
            "--rc-file" => {
                rc_file = Some(std::path::PathBuf::from(string_arg(rest, index)?));
                index += 1;
            }
            "--proxy-port" => {
                let raw = string_arg(rest, index)?;
                let port: u16 = raw
                    .parse()
                    .map_err(|_| CliError::Usage(format!("invalid --proxy-port {raw}")))?;
                proxy_port_override = Some(port);
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(CliError::Usage(format!("unknown shim flag {other}")));
            }
            tool => tools.push(tool.to_string()),
        }
        index += 1;
    }

    let home = options.home();
    let shim_dir = shim::resolve_shim_dir(shim_dir_override.as_deref());
    let proxy_port = shim::resolve_frontend_port(&home, proxy_port_override);
    let ca_cert =
        qioqio_platform::CaStorePaths::under(home.join("runtime/router/state")).cert_path();

    match sub {
        "install" => {
            let report = shim::install_shims(&shim_dir, &tools, proxy_port, Some(&ca_cert))?;
            if let Some(ref rc) = rc_file {
                shim::apply_path_block(rc, &shim_dir)?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&report)
                    .map_err(|e| CliError::Local(e.to_string()))?
            );
            Ok(())
        }
        "uninstall" => {
            let removed = shim::uninstall_shims(&shim_dir, &tools)?;
            if let Some(ref rc) = rc_file {
                let _ = shim::remove_path_block(rc)?;
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "shimDir": shim_dir.display().to_string(),
                    "removed": removed,
                }))
                .map_err(|e| CliError::Local(e.to_string()))?
            );
            Ok(())
        }
        "status" => {
            let path_env = std::env::var("PATH").unwrap_or_default();
            let report = shim::status_with_path(&shim_dir, &tools, proxy_port, &path_env);
            println!(
                "{}",
                serde_json::to_string_pretty(&report)
                    .map_err(|e| CliError::Local(e.to_string()))?
            );
            Ok(())
        }
        "path-block" => {
            print!("{}", shim::format_path_block(&shim_dir));
            Ok(())
        }
        other => Err(CliError::Usage(format!("unknown shim subcommand {other}"))),
    }
}

fn launch_command(args: &[String], options: &GlobalOptions) -> Result<i32, CliError> {
    let mut proxy_url_override: Option<String> = None;
    let mut agent_label: Option<String> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--" => {
                index += 1;
                break;
            }
            "--proxy-url" => {
                proxy_url_override = Some(string_arg(args, index)?);
                index += 1;
            }
            "--agent" => {
                agent_label = Some(string_arg(args, index)?);
                index += 1;
            }
            other if other.starts_with('-') => {
                return Err(CliError::Usage(format!("unknown launch flag {other}")));
            }
            _ => break,
        }
        index += 1;
    }

    let Some(executable) = args.get(index) else {
        return Err(CliError::Usage(
            "usage: qioqio launch [--proxy-url URL] [--] <command> [args...]".into(),
        ));
    };
    let child_args = &args[(index + 1)..];
    let home = options.home();
    let proxy_port = shim::resolve_frontend_port(&home, None);
    let proxy_url = proxy_url_override.unwrap_or_else(|| format!("http://127.0.0.1:{proxy_port}"));
    let ca_cert =
        qioqio_platform::CaStorePaths::under(home.join("runtime/router/state")).cert_path();
    let ca_opt = ca_cert.exists().then_some(ca_cert.as_path());
    shim::run_launch_wrapper(
        executable,
        child_args,
        &proxy_url,
        ca_opt,
        agent_label.as_deref(),
    )
}

fn config_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    match args.first().map(String::as_str) {
        Some("get") | None => print_json(client.call("GET", "/api/config", None)?),
        Some("set") => {
            let mut patch = json!({});
            // index 从 1 起：跳过子命令词 `set`。
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--launch-at-login" => {
                        let value = bool_arg(args, index)?;
                        patch["launchAtLogin"] = Value::Bool(value);
                        index += 1;
                    }
                    "--upstream" => {
                        let value = args
                            .get(index + 1)
                            .ok_or_else(|| CliError::Usage("--upstream requires a value".into()))?
                            .clone();
                        // upstream 属 ports 对象：读当前 config 合并后整对象 PATCH。
                        let current = client.call("GET", "/api/config", None)?;
                        let body = current.json().map_err(api_body_error)?;
                        let mut ports = body.get("ports").cloned().ok_or_else(|| {
                            CliError::Local("config response missing ports".into())
                        })?;
                        ports["upstream"] = Value::String(value);
                        patch["ports"] = ports;
                        index += 1; // 再吃掉 value（循环底部再 +1）
                    }
                    other => {
                        return Err(CliError::Usage(format!("unknown config set flag {other}")));
                    }
                }
                index += 1;
            }
            let response = client.call("PATCH", "/api/config", Some(&patch))?;
            print_json(response)
        }
        Some(other) => Err(CliError::Usage(format!(
            "unknown config subcommand {other}"
        ))),
    }
}

fn settings_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    match args.first().map(String::as_str) {
        Some("get") | None => print_json(client.call("GET", "/api/settings", None)?),
        Some("set") => {
            let mut patch = json!({});
            // index 从 1 起：跳过子命令词 `set`。
            let mut index = 1;
            while index < args.len() {
                match args[index].as_str() {
                    "--timeout" => {
                        patch["timeout"] = number_arg(args, index)?;
                        index += 1;
                    }
                    "--retries" => {
                        patch["retries"] = number_arg(args, index)?;
                        index += 1;
                    }
                    "--concurrency" => {
                        patch["concurrency"] = number_arg(args, index)?;
                        index += 1;
                    }
                    "--log-retention" => {
                        patch["logRetention"] = number_arg(args, index)?;
                        index += 1;
                    }
                    "--log-storage-limit-mb" => {
                        patch["logStorageLimitMb"] = number_arg(args, index)?;
                        index += 1;
                    }
                    "--redact" | "--telemetry" | "--menubar-icon" | "--https-inspection"
                    | "--store-bodies" | "--dev-mode" => {
                        let key = match args[index].as_str() {
                            "--redact" => "redact",
                            "--telemetry" => "telemetry",
                            "--menubar-icon" => "menubarIcon",
                            "--store-bodies" => "storeBodies",
                            "--dev-mode" => "devMode",
                            _ => "httpsInspection",
                        };
                        patch[key] = Value::Bool(bool_arg(args, index)?);
                        index += 1;
                    }
                    "--appearance" => {
                        patch["appearance"] = Value::String(string_arg(args, index)?);
                        index += 1;
                    }
                    "--close-behavior" => {
                        patch["closeBehavior"] = Value::String(string_arg(args, index)?);
                        index += 1;
                    }
                    "--traffic-mode" => {
                        patch["trafficMode"] = Value::String(string_arg(args, index)?);
                        index += 1;
                    }
                    other => {
                        return Err(CliError::Usage(format!(
                            "unknown settings set flag {other}"
                        )));
                    }
                }
                index += 1;
            }
            let response = client.call("PATCH", "/api/settings", Some(&patch))?;
            print_json(response)
        }
        Some(other) => Err(CliError::Usage(format!(
            "unknown settings subcommand {other}"
        ))),
    }
}

fn storage_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    match args.first().map(String::as_str) {
        Some("status") | None => print_json(client.call("GET", "/api/storage", None)?),
        Some("clear-media") => print_json(client.call("POST", "/api/storage/clear-media", None)?),
        Some("clear-bodies") => {
            print_json(client.call("POST", "/api/storage/clear-bodies", None)?)
        }
        Some("clear-all") => print_json(client.call("POST", "/api/storage/clear-all", None)?),
        Some(other) => Err(CliError::Usage(format!(
            "unknown storage subcommand {other}"
        ))),
    }
}

fn requests_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    // `requests get <id>`：单条完整记录（正文 + 开发模式字段；列表不带，
    // 见 daemon `GET /api/requests`）。
    if args.first().map(String::as_str) == Some("get") {
        let id = args
            .get(1)
            .ok_or_else(|| CliError::Usage("usage: qioqio requests get <requestId>".to_string()))?;
        return print_json(client.call(
            "GET",
            &format!("/api/requests/{}", urlencode(id)),
            None,
        )?);
    }
    let mut query: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--limit" => {
                query.push(format!("limit={}", number_arg(args, index)?));
                index += 1;
            }
            "--status" => {
                query.push(format!("status={}", string_arg(args, index)?));
                index += 1;
            }
            "--q" => {
                query.push(format!("q={}", urlencode(&string_arg(args, index)?)));
                index += 1;
            }
            "--endpoint-id" => {
                query.push(format!("endpointId={}", string_arg(args, index)?));
                index += 1;
            }
            "--agent-id" => {
                query.push(format!("agentId={}", string_arg(args, index)?));
                index += 1;
            }
            "--since-id" => {
                query.push(format!("sinceId={}", string_arg(args, index)?));
                index += 1;
            }
            "--modified-only" => query.push("modifiedOnly=true".to_string()),
            "--model-only" => query.push("modelOnly=true".to_string()),
            other => return Err(CliError::Usage(format!("unknown requests flag {other}"))),
        }
        index += 1;
    }
    let path = if query.is_empty() {
        "/api/requests".to_string()
    } else {
        format!("/api/requests?{}", query.join("&"))
    };
    print_json(client.call("GET", &path, None)?)
}

fn usage_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    let mut query: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--group-by" => {
                query.push(format!("groupBy={}", string_arg(args, index)?));
                index += 1;
            }
            "--from" => {
                query.push(format!("from={}", number_arg(args, index)?));
                index += 1;
            }
            "--to" => {
                query.push(format!("to={}", number_arg(args, index)?));
                index += 1;
            }
            other => return Err(CliError::Usage(format!("unknown usage flag {other}"))),
        }
        index += 1;
    }
    let path = if query.is_empty() {
        "/api/usage".to_string()
    } else {
        format!("/api/usage?{}", query.join("&"))
    };
    print_json(client.call("GET", &path, None)?)
}

fn diagnostics_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    let mut body = json!({});
    let mut index = 0;
    while index < args.len() {
        if args[index].as_str() == "--checks" {
            let value = string_arg(args, index)?;
            let checks: Vec<&str> = value.split(',').map(str::trim).collect();
            body["checks"] = json!(checks);
            index += 1;
        }
        index += 1;
    }
    print_json(client.call("POST", "/api/diagnostics/checks", Some(&body))?)
}

fn dry_run_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    let mut body = json!({});
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--host" => {
                body["host"] = Value::String(string_arg(args, index)?);
                index += 1;
            }
            "--port" => {
                body["port"] = number_arg(args, index)?;
                index += 1;
            }
            "--path" => {
                body["path"] = Value::String(string_arg(args, index)?);
                index += 1;
            }
            "--method" => {
                body["method"] = Value::String(string_arg(args, index)?);
                index += 1;
            }
            "--app-key" => {
                body["appStableKey"] = Value::String(string_arg(args, index)?);
                index += 1;
            }
            "--ingress-mode" => {
                body["ingressMode"] = Value::String(string_arg(args, index)?);
                index += 1;
            }
            other => return Err(CliError::Usage(format!("unknown dry-run flag {other}"))),
        }
        index += 1;
    }
    if body["host"].is_null() || body["port"].is_null() {
        return Err(CliError::Usage("dry-run requires --host and --port".into()));
    }
    if body["ingressMode"].is_null() {
        body["ingressMode"] = Value::String("system_proxy".into());
    }
    print_json(client.call("POST", "/api/rules/dry-run", Some(&body))?)
}

fn events_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    let mut query: Vec<String> = Vec::new();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--types" => {
                query.push(format!("types={}", urlencode(&string_arg(args, index)?)));
                index += 1;
            }
            "--last-id" => {
                query.push(format!("lastId={}", string_arg(args, index)?));
                index += 1;
            }
            other => return Err(CliError::Usage(format!("unknown events flag {other}"))),
        }
        index += 1;
    }
    let mut path = "/api/events".to_string();
    if !query.is_empty() {
        path.push('?');
        path.push_str(&query.join("&"));
    }
    client.sse_tail(&path, |line| println!("{line}"))?;
    Ok(())
}

fn mcp_command(args: &[String], client: &ControlClient) -> Result<(), CliError> {
    let sub = args.first().map(String::as_str).unwrap_or("serve");
    let rest = args.get(1..).unwrap_or(&[]);
    match sub {
        "serve" => {
            let mut agent_id: Option<String> = None;
            let mut idx = 0;
            while idx < rest.len() {
                match rest[idx].as_str() {
                    "--agent" => {
                        agent_id = Some(string_arg(rest, idx)?);
                        idx += 1;
                    }
                    other => {
                        return Err(CliError::Usage(format!("unknown mcp serve flag {other}")));
                    }
                }
                idx += 1;
            }
            let stdin = std::io::stdin();
            let stdout = std::io::stdout();
            mcp::serve_mcp_stdio(client, stdin.lock(), stdout.lock(), agent_id.as_deref())
        }
        "snippets" => {
            let resp = client.call("GET", "/api/mcp/client-snippets", None)?;
            print_json(resp)
        }
        other => Err(CliError::Usage(format!(
            "unknown mcp subcommand {other} (expected serve|snippets)"
        ))),
    }
}

fn bool_arg(args: &[String], index: usize) -> Result<bool, CliError> {
    let value = args
        .get(index + 1)
        .ok_or_else(|| CliError::Usage(format!("{} requires true|false", args[index])))?;
    value
        .parse::<bool>()
        .map_err(|_| CliError::Usage(format!("{} expects true|false, got {value}", args[index])))
}

fn number_arg(args: &[String], index: usize) -> Result<Value, CliError> {
    let value = args
        .get(index + 1)
        .ok_or_else(|| CliError::Usage(format!("{} requires a number", args[index])))?;
    value
        .parse::<u64>()
        .map(Value::from)
        .map_err(|_| CliError::Usage(format!("{} expects a number, got {value}", args[index])))
}

fn string_arg(args: &[String], index: usize) -> Result<String, CliError> {
    args.get(index + 1)
        .cloned()
        .ok_or_else(|| CliError::Usage(format!("{} requires a value", args[index])))
}

fn urlencode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// 打印 API 响应；错误状态码 → [`CliError::Api`]（信封原样透传）。
fn print_json(response: Response) -> Result<(), CliError> {
    if response.status >= 400 {
        return Err(CliError::Api {
            status: response.status,
            body: response.body,
        });
    }
    match response.json() {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_else(|_| response.body.clone())
            );
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

fn api_body_error(err: qioqio_gateway_cli::client::ClientError) -> CliError {
    CliError::Local(format!("response body: {err}"))
}

fn print_help() {
    println!("{} {}", qioqio_core::APP_NAME, qioqio_core::VERSION);
    println!();
    println!("用法: qioqio [--port N] [--home DIR] [--token TOKEN] <命令>");
    println!();
    println!("状态:");
    println!("  health                    GET /api/health（匿名）");
    println!("  status                    GET /api/status");
    println!("  diagnostics [--checks a,b] POST /api/diagnostics/checks");
    println!("  events [--types t1,t2]    SSE 事件流 tail（Ctrl-C 结束）");
    println!("  mcp serve [--agent ID]    stdio NDJSON <-> Daemon /api/mcp 统一能力桥接");
    println!("  mcp snippets              获取各客户端 MCP 只读配置片段");
    println!("  shutdown                  POST /api/shutdown");
    println!("配置:");
    println!("  config get|set            GET/PATCH /api/config");
    println!("                            set --launch-at-login true|false | --upstream URL");
    println!("  settings get|set          GET/PATCH /api/settings");
    println!("                            set --timeout N --retries N --concurrency N");
    println!("                               --log-retention N --log-storage-limit-mb N");
    println!("                               --redact b --telemetry b --store-bodies b");
    println!("                               --dev-mode b --appearance v --close-behavior v ...");
    println!("  storage [status|clear-media|clear-bodies|clear-all]");
    println!("                            日志磁盘占用统计与清理（clear-media 保留文本正文）");
    println!("策略:");
    println!("  policy                    GET /api/policy（evaluator 输入快照）");
    println!("  dry-run --host H --port P [--path P] [--method M] [--app-key K]");
    println!("          [--ingress-mode mode]");
    println!("观测:");
    println!("  requests [--limit N] [--status S] [--q Q] [--endpoint-id ID]");
    println!("           [--agent-id ID] [--since-id ID] [--modified-only] [--model-only]");
    println!("  requests get <id>         单条完整记录（正文 + 开发模式字段）");
    println!("  usage [--group-by model|agent|endpoint|provider] [--from MS] [--to MS]");
    println!("  providers                 GET /api/providers（无 key）");
    println!("  ingress                   GET /api/ingress");
    println!("本地（daemon 停止时可用）:");
    println!("  ca init|info              生成本地 CA 材料（0600；不自动信任）");
    println!("  recover [--status] [--force]");
    println!("                            本地系统代理紧急恢复（不依赖运行中的 Daemon）");
    println!("  shim install|uninstall|status|path-block [--dir DIR] [--rc-file FILE] [TOOLS...]");
    println!("  launch [--proxy-url URL] [--] <cmd> [args...]");
    println!("  --version                 打印版本");
}
