//! qioqio CLI：不启动 GUI 时调试配置与网关模型。
//!
//! 用法：`qioqio-cli [--print-config]`

use qioqio_core::{AppConfig, APP_NAME, VERSION};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{APP_NAME} {VERSION}");
        return;
    }

    let config = AppConfig::default();
    if args.iter().any(|a| a == "--print-config") {
        println!("config: log_level={}, capture_loopback={}", config.log_level, config.capture_loopback);
    } else {
        print_help();
    }
}

fn print_help() {
    println!("{APP_NAME} {VERSION}");
    println!();
    println!("用法: qioqio-cli <命令>");
    println!();
    println!("命令:");
    println!("  --print-config   打印当前生效配置");
    println!("  --version        打印版本");
}
