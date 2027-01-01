//! Native GPUI Master-Detail modal for connecting to SSH hosts and opening remote folders
//! via persistent `qioqio-remote-server` (Linux / macOS / Windows).
//!
//! Layout discipline:
//! - Master-detail split sheet (`760px × 560px`, `overflow_hidden`, `style_floating_bubble` +
//!   `motion::animate_modal_card`) matching QioQio's native modal family.
//! - Left column (`224px`, `bg_sidebar`): scrollable `~/.ssh/config` host list without pill soup.
//! - Right column (`flex_1`, `min_w_0`): host bar, path toolbar, actionable diagnostic banner
//!   (including safe `StrictHostKeyChecking=accept-new` retry), and remote directory explorer.
//! - Clean footer with native `Switch` for zero-key `LlmTunnel` — zero text or button overflow.

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Icon, Sizable as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, ClickEvent, ElementId, Entity, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
    transparent_black,
};

use crate::i18n::{Locale, tr};
use crate::infra::ssh_config::discover_ssh_config_hosts;
use crate::state::AppState;
use crate::state::remote_workspace::{RemoteHostStatus, parent_remote_path};
use crate::theme::DesktopPalette;
use crate::ui::context_menu::with_input_edit_context_menu;
use crate::ui::controls::{
    ControlSize, ControlTone, action_button, icon_button, style_dialog_panel,
};
use crate::ui::motion;

enum SshErrorHint {
    HostKeyUnknown,
    AuthDenied,
    GlibcMismatch,
    ServerMissing,
    Generic,
}

fn classify_ssh_error(raw: &str) -> SshErrorHint {
    let lower = raw.to_ascii_lowercase();
    if lower.contains("host key verification failed") || lower.contains("remote host identification") {
        SshErrorHint::HostKeyUnknown
    } else if lower.contains("permission denied") || lower.contains("publickey") {
        SshErrorHint::AuthDenied
    } else if lower.contains("glibc_") || lower.contains("libc.so.6") {
        SshErrorHint::GlibcMismatch
    } else if lower.contains("not installed")
        || lower.contains("no local package found")
        || lower.contains("qioqio-remote-server")
    {
        SshErrorHint::ServerMissing
    } else {
        SshErrorHint::Generic
    }
}

/// Renders the redesigned Master-Detail "Open Remote Folder via SSH" modal dialog.
pub fn render_remote_ssh_modal(
    app_state: &Entity<AppState>,
    palette: &DesktopPalette,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let (locale, modal, host_statuses) = {
        let store = &app_state.read(cx).store;
        (
            store.active_locale(),
            store.remote_ssh_modal.clone(),
            store.remote_workspace.statuses.clone(),
        )
    };
    let ssh_hosts = if let Some(cached) = modal.cached_ssh_hosts.clone() {
        cached
    } else {
        let discovered = discover_ssh_config_hosts();
        app_state.update(cx, |s, _| {
            s.store.remote_ssh_modal.cached_ssh_hosts = Some(discovered.clone());
        });
        discovered
    };

    let host_input = window.use_keyed_state("remote-ssh-host-in", cx, |window, cx| {
        InputState::new(window, cx).placeholder(tr(
            locale,
            "user@host[:port] or SSH config alias",
            "user@host[:port] 或 SSH 配置别名",
        ))
    });
    let path_input = window.use_keyed_state("remote-ssh-path-in", cx, |window, cx| {
        InputState::new(window, cx).placeholder(tr(
            locale,
            "Remote directory (e.g. /workspace/app, ~, C:\\work)",
            "远端目录路径（如 /workspace/app、~ 或 C:\\work）",
        ))
    });
    let last_synced_rev = window.use_keyed_state("remote-ssh-path-sync-rev", cx, |_, _| 0u64);

    if *last_synced_rev.read(cx) != modal.path_sync_rev && !modal.current_path.is_empty() {
        let resolved = modal.current_path.clone();
        path_input.update(cx, |i, cx| i.set_value(resolved, window, cx));
        last_synced_rev.update(cx, |r, _| *r = modal.path_sync_rev);
    }

    let current_host_val = host_input.read(cx).value().trim().to_owned();
    let has_host = !current_host_val.is_empty();
    let is_connected = modal.remote_os.is_some() && !modal.current_path.is_empty();
    let total_ssh_hosts = ssh_hosts.len();
    let dir_entries: Vec<_> = modal.entries.iter().filter(|e| e.is_dir).cloned().collect();
    let total_files = modal.entries.len().saturating_sub(dir_entries.len());

    let st_backdrop = app_state.clone();
    let st_close = app_state.clone();
    let st_cancel = app_state.clone();
    let st_connect = app_state.clone();
    let st_refresh = app_state.clone();
    let st_hosts_refresh = app_state.clone();
    let st_up = app_state.clone();
    let st_open = app_state.clone();
    let st_tunnel = app_state.clone();

    let host_for_conn = host_input.clone();
    let path_for_conn = path_input.clone();
    let host_for_ref = host_input.clone();
    let path_for_ref = path_input.clone();
    let host_for_up = host_input.clone();
    let path_for_up = path_input.clone();
    let host_for_open = host_input.clone();
    let path_for_open = path_input.clone();
    let current_path_up = modal.current_path.clone();
    let current_os_up = modal.remote_os;
    let use_tunnel = modal.use_local_llm_tunnel;

    // Left rail: ~/.ssh/config hosts
    let left_rail = v_flex()
        .w(px(228.0))
        .flex_shrink_0()
        .h_full()
        .min_h_0()
        .bg(palette.bg_sidebar)
        .border_r_1()
        .border_color(palette.border_subtle)
        .child(
            h_flex()
                .w_full()
                .px_3p5()
                .py_2p5()
                .justify_between()
                .items_center()
                .border_b_1()
                .border_color(palette.border_subtle)
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "SSH hosts (~/.ssh/config)", "SSH 主机 (~/.ssh/config)")),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1()
                        .when(!ssh_hosts.is_empty(), |row| {
                            row.child(
                                div()
                                    .px_1p5()
                                    .rounded_full()
                                    .bg(palette.bg_surface)
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(ssh_hosts.len().to_string()),
                            )
                        })
                        .child(
                            icon_button(
                                "remote-ssh-hosts-refresh-btn",
                                LucideIcon::RefreshCw,
                                ControlSize::Compact,
                                palette,
                            )
                            .tooltip(tr(locale, "Reload ~/.ssh/config", "重新加载 ~/.ssh/config"))
                            .on_click(move |_, _, cx| {
                                st_hosts_refresh.update(cx, |s, cx| {
                                    s.store.remote_ssh_modal.refresh_cached_ssh_hosts();
                                    cx.notify();
                                });
                            }),
                        ),
                ),
        )
        .child(
            v_flex()
                .id("remote-ssh-hosts-scroll")
                .flex_1()
                .min_h_0()
                .w_full()
                .p_2()
                .gap_1()
                .overflow_y_scrollbar()
                .when(ssh_hosts.is_empty(), |col| {
                    col.child(
                        v_flex()
                            .p_3()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(tr(locale, "No hosts in ~/.ssh/config", "未发现 ~/.ssh/config 主机")),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "Enter user@host directly on the right.",
                                        "可直接在右侧输入 user@host 连接。",
                                    )),
                            ),
                    )
                })
                .children(ssh_hosts.into_iter().enumerate().map(|(idx, entry)| {
                    let alias = entry.alias.clone();
                    let detail = entry.display_detail();
                    let show_detail = !detail.is_empty() && detail != alias;
                    let selected = current_host_val == alias || current_host_val == detail;
                    let status = host_statuses
                        .get(&alias)
                        .or_else(|| host_statuses.get(&detail));
                    let status_dot = match status {
                        Some(RemoteHostStatus::Connected { .. }) => Some(palette.success),
                        Some(RemoteHostStatus::Error(_)) => Some(palette.danger),
                        _ => None,
                    };
                    let host_in = host_input.clone();
                    let st_pick = app_state.clone();

                    h_flex()
                        .id(ElementId::Name(format!("rssh-host-{idx}").into()))
                        .w_full()
                        .min_w_0()
                        .min_h(px(40.0))
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded(palette.controls.radius_md)
                        .gap_2()
                        .items_center()
                        .bg(if selected {
                            palette.bg_row_active
                        } else {
                            transparent_black()
                        })
                        .hover(|s| {
                            if selected {
                                s.bg(palette.bg_row_active)
                            } else {
                                s.bg(palette.bg_row_hover)
                            }
                        })
                        .on_click(move |_, window, cx| {
                            let target_alias = alias.clone();
                            host_in.update(cx, |i, cx| i.set_value(target_alias.clone(), window, cx));
                            st_pick.update(cx, |s, cx| {
                                s.store.remote_ssh_modal.host_spec = target_alias;
                                s.store.remote_ssh_modal.error = None;
                                cx.notify();
                            });
                        })
                        .when_some(status_dot, |row, dot| {
                            row.child(
                                div()
                                    .flex_shrink_0()
                                    .size(px(6.0))
                                    .rounded_full()
                                    .bg(dot),
                            )
                        })
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    div()
                                        .w_full()
                                        .truncate()
                                        .text_size(palette.fonts.sm)
                                        .font_weight(if selected {
                                            gpui_kit::FontWeight::SEMIBOLD
                                        } else {
                                            gpui_kit::FontWeight::MEDIUM
                                        })
                                        .text_color(if selected {
                                            palette.accent
                                        } else {
                                            palette.text_primary
                                        })
                                        .child(entry.alias),
                                )
                                .when(show_detail, |col| {
                                    col.child(
                                        div()
                                            .w_full()
                                            .truncate()
                                            .text_size(palette.fonts.micro)
                                            .text_color(palette.text_muted)
                                            .child(detail),
                                    )
                                }),
                        )
                })),
        )
        .when(total_ssh_hosts > 8, |rail| {
            rail.child(
                div()
                    .w_full()
                    .px_3()
                    .py_1p5()
                    .border_t_1()
                    .border_color(palette.border_subtle)
                    .text_size(palette.fonts.micro)
                    .text_color(palette.text_muted)
                    .child(match locale {
                        Locale::ZhCn => format!("共 {total_ssh_hosts} 台主机 · 滚动查看更多"),
                        Locale::EnUs => format!("{total_ssh_hosts} hosts · Scroll for more"),
                    }),
            )
        });

    // Right pane: Host bar + Path toolbar + Actionable Error + Directory explorer
    let right_pane = v_flex()
        .flex_1()
        .min_w_0()
        .h_full()
        .min_h_0()
        .p_4()
        .gap_3()
        .bg(palette.bg_surface)
        // 1. Target host row
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .text_size(palette.fonts.micro)
                        .font_weight(gpui_kit::FontWeight::MEDIUM)
                        .text_color(palette.text_muted)
                        .child(tr(locale, "Target host", "目标主机")),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_2()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(with_input_edit_context_menu(
                                    Input::new(&host_input).small(),
                                    &host_input,
                                    app_state,
                                )),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                action_button(
                                    "remote-ssh-connect-btn",
                                    if modal.loading {
                                        tr(locale, "Connecting…", "连接中…")
                                    } else if is_connected {
                                        tr(locale, "Reconnect", "重新连接")
                                    } else {
                                        tr(locale, "Connect", "连接")
                                    },
                                    if is_connected {
                                        ControlTone::Secondary
                                    } else {
                                        ControlTone::Primary
                                    },
                                    ControlSize::Default,
                                    palette,
                                )
                                .disabled(!has_host || modal.loading)
                                .on_click(move |_, _, cx| {
                                    let host = host_for_conn.read(cx).value().to_string();
                                    let path = path_for_conn.read(cx).value().to_string();
                                    let opt_path = (!path.trim().is_empty()).then_some(path);
                                    st_connect.update(cx, |s, cx| {
                                        s.browse_remote_ssh_folder(host, opt_path, cx);
                                    });
                                }),
                            ),
                        ),
                ),
        )
        // 2. Remote path navigation toolbar
        .child(
            v_flex()
                .w_full()
                .min_w_0()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_size(palette.fonts.micro)
                                .font_weight(gpui_kit::FontWeight::MEDIUM)
                                .text_color(palette.text_muted)
                                .child(tr(locale, "Remote path", "远端目录")),
                        )
                        .when_some(modal.remote_os, |row, os| {
                            row.child(
                                div()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(format!(
                                        "{} · {} {}",
                                        os.as_str(),
                                        dir_entries.len(),
                                        tr(locale, "folders", "个文件夹")
                                    )),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div().flex_shrink_0().child(
                                icon_button(
                                    "remote-ssh-up-btn",
                                    LucideIcon::ArrowUp,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(!is_connected || modal.loading)
                                .tooltip(tr(locale, "Parent directory", "上级目录"))
                                .on_click(move |_, window, cx| {
                                    let host = host_for_up.read(cx).value().to_string();
                                    let cur = path_for_up.read(cx).value().to_string();
                                    let base = if cur.trim().is_empty() {
                                        current_path_up.clone()
                                    } else {
                                        cur
                                    };
                                    let parent = parent_remote_path(&base, current_os_up);
                                    path_for_up.update(cx, |i, cx| {
                                        i.set_value(parent.clone(), window, cx);
                                    });
                                    st_up.update(cx, |s, cx| {
                                        s.browse_remote_ssh_folder(host, Some(parent), cx);
                                    });
                                }),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(with_input_edit_context_menu(
                                    Input::new(&path_input).small().disabled(!has_host),
                                    &path_input,
                                    app_state,
                                )),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                icon_button(
                                    "remote-ssh-refresh-btn",
                                    LucideIcon::RefreshCw,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .disabled(!is_connected || modal.loading)
                                .tooltip(tr(locale, "Refresh folder", "刷新目录"))
                                .on_click(move |_, _, cx| {
                                    let host = host_for_ref.read(cx).value().to_string();
                                    let path = path_for_ref.read(cx).value().to_string();
                                    let opt_path = (!path.trim().is_empty()).then_some(path);
                                    st_refresh.update(cx, |s, cx| {
                                        s.browse_remote_ssh_folder(host, opt_path, cx);
                                    });
                                }),
                            ),
                        ),
                ),
        )
        // 3. Soft, actionable error callout (never raw harsh red wireframe)
        .when_some(modal.error.clone(), |col, err| {
            let hint = classify_ssh_error(&err);
            let (title, advice) = match hint {
                SshErrorHint::HostKeyUnknown => (
                    tr(locale, "Host key not yet trusted", "首次连接需信任主机指纹"),
                    tr(
                        locale,
                        "This host is not in ~/.ssh/known_hosts. Accept new key safely via accept-new?",
                        "该主机指纹尚未写入 ~/.ssh/known_hosts。可安全启用 accept-new 信任首次连接并重试。",
                    ),
                ),
                SshErrorHint::AuthDenied => (
                    tr(locale, "SSH key authentication failed", "SSH 密钥认证失败"),
                    tr(
                        locale,
                        "Ensure your SSH key is loaded in ssh-agent or configured via IdentityFile in ~/.ssh/config.",
                        "请确认私钥已加入 ssh-agent 或在 ~/.ssh/config 中配置了对应的 IdentityFile。",
                    ),
                ),
                SshErrorHint::GlibcMismatch => (
                    tr(
                        locale,
                        "Remote Linux GLIBC is older than pushed binary",
                        "远端 Linux 的 GLIBC 版本低于推送的二进制",
                    ),
                    tr(
                        locale,
                        "Build a static musl binary (`cargo build --release --target x86_64-unknown-linux-musl -p qioqio-remote-server`) or place the musl release archive in ~/.qioqio/cache/remote-server/.",
                        "请编译静态 musl 二进制（`cargo build --release --target x86_64-unknown-linux-musl -p qioqio-remote-server`），或将官方 musl 发布包放入 ~/.qioqio/cache/remote-server/。",
                    ),
                ),
                SshErrorHint::ServerMissing => (
                    tr(
                        locale,
                        "Auto-deploy needs a matching remote-server binary",
                        "自动部署未找到匹配的 qioqio-remote-server 包",
                    ),
                    tr(
                        locale,
                        "Build `cargo build --release -p qioqio-remote-server` for same-OS hosts, or put the target OS archive into ~/.qioqio/cache/remote-server/.",
                        "同架构主机请先执行 `cargo build --release -p qioqio-remote-server`；跨平台主机请将对应系统的发布包放入 ~/.qioqio/cache/remote-server/。",
                    ),
                ),
                SshErrorHint::Generic => (
                    tr(locale, "SSH connection failed", "SSH 连接失败"),
                    "",
                ),
            };
            let show_trust_retry = matches!(hint, SshErrorHint::HostKeyUnknown);
            let clean_err = err
                .strip_prefix("backend error: ")
                .or_else(|| err.strip_prefix("protocol error: "))
                .unwrap_or(&err)
                .to_owned();
            let st_trust = app_state.clone();
            let host_trust = host_input.clone();
            let path_trust = path_input.clone();

            col.child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2p5()
                    .gap_1p5()
                    .rounded(palette.controls.radius_lg)
                    .bg(palette.danger.opacity(0.08))
                    .border_1()
                    .border_color(palette.danger.opacity(0.26))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap_1p5()
                            .child(
                                Icon::new(LucideIcon::TriangleAlert)
                                    .size(palette.icon(13.0))
                                    .text_color(palette.danger),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                                    .text_color(palette.danger)
                                    .child(title),
                            ),
                    )
                    .when(!advice.is_empty(), |box_c| {
                        box_c.child(
                            div()
                                .w_full()
                                .text_size(palette.fonts.micro)
                                .text_color(palette.text_secondary)
                                .child(advice),
                        )
                    })
                    .child(
                        div()
                            .w_full()
                            .text_size(palette.fonts.micro)
                            .text_color(palette.text_muted)
                            .child(clean_err),
                    )
                    .when(show_trust_retry, |box_c| {
                        box_c.child(
                            h_flex().pt_0p5().child(
                                action_button(
                                    "remote-ssh-trust-retry",
                                    tr(
                                        locale,
                                        "Trust new host key & retry",
                                        "信任新主机指纹并重试",
                                    ),
                                    ControlTone::Secondary,
                                    ControlSize::Compact,
                                    palette,
                                )
                                .on_click(move |_, _, cx| {
                                    let host = host_trust.read(cx).value().to_string();
                                    let path = path_trust.read(cx).value().to_string();
                                    let opt_path = (!path.trim().is_empty()).then_some(path);
                                    st_trust.update(cx, |s, cx| {
                                        s.store.remote_ssh_modal.accept_new_host_key = true;
                                        s.browse_remote_ssh_folder(host, opt_path, cx);
                                    });
                                }),
                            ),
                        )
                    }),
            )
        })
        // 4. Remote directory explorer (flex_1 so it fills remaining space cleanly)
        .child(
            v_flex()
                .id("remote-ssh-dir-list")
                .flex_1()
                .min_h_0()
                .w_full()
                .rounded(palette.controls.radius_lg)
                .bg(palette.bg_canvas)
                .border_1()
                .border_color(palette.border_subtle)
                .p_1p5()
                .gap_0p5()
                .overflow_y_scrollbar()
                .when(dir_entries.is_empty(), |list| {
                    list.child(
                        v_flex()
                            .size_full()
                            .items_center()
                            .justify_center()
                            .gap_1p5()
                            .p_4()
                            .child(
                                Icon::new(LucideIcon::FolderOpen)
                                    .size(palette.icon(20.0))
                                    .text_color(palette.text_muted),
                            )
                            .child(
                                div()
                                    .text_size(palette.fonts.xs)
                                    .text_color(palette.text_secondary)
                                    .child(if modal.loading {
                                        tr(
                                            locale,
                                            "Probing host & auto-deploying qioqio-remote-server…",
                                            "正在探测主机并自动部署 qioqio-remote-server…",
                                        )
                                    } else if modal.error.is_some() {
                                        tr(
                                            locale,
                                            "Resolve the connection error above to browse remote folders.",
                                            "解决上方连接错误后，远端目录将显示在此处。",
                                        )
                                    } else if modal.remote_os.is_some() {
                                        if total_files > 0 {
                                            tr(
                                                locale,
                                                "No subfolders here — click Open Remote Project to open this folder.",
                                                "当前目录无子文件夹，可直接点击右下角「打开远程项目」。",
                                            )
                                        } else {
                                            tr(locale, "This remote directory is empty.", "该远端目录为空。")
                                        }
                                    } else {
                                        tr(
                                            locale,
                                            "Pick a host on the left or enter user@host, then click Connect.",
                                            "在左侧选择主机或输入 user@host 后点击「连接」。",
                                        )
                                    }),
                            ),
                    )
                })
                .children(dir_entries.into_iter().enumerate().map(|(idx, entry)| {
                    let entry_path = entry.path.as_str().to_owned();
                    let st_nav = app_state.clone();
                    let host_nav = host_input.clone();
                    let path_nav = path_input.clone();
                    h_flex()
                        .id(ElementId::Name(format!("rssh-dir-{idx}").into()))
                        .w_full()
                        .min_w_0()
                        .cursor_pointer()
                        .px_2p5()
                        .py_1p5()
                        .rounded(palette.controls.radius_md)
                        .items_center()
                        .gap_2()
                        .hover(|s| s.bg(palette.bg_row_hover))
                        .on_click(move |_, window, cx| {
                            let host = host_nav.read(cx).value().to_string();
                            let next = entry_path.clone();
                            path_nav.update(cx, |i, cx| {
                                i.set_value(next.clone(), window, cx);
                            });
                            st_nav.update(cx, |s, cx| {
                                s.browse_remote_ssh_folder(host, Some(next), cx);
                            });
                        })
                        .child(
                            Icon::new(LucideIcon::Folder)
                                .size(palette.icon(14.0))
                                .text_color(palette.accent),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(palette.fonts.sm)
                                .text_color(palette.text_primary)
                                .child(entry.name),
                        )
                        .child(
                            Icon::new(LucideIcon::ChevronRight)
                                .size(palette.icon(12.0))
                                .text_color(palette.text_muted),
                        )
                })),
        );

    let vp = window.viewport_size();
    let modal_w = (vp.width - px(32.0)).min(px(760.0)).max(px(360.0));
    let modal_h = (vp.height - px(32.0)).min(px(560.0)).max(px(320.0));

    let modal_card = style_dialog_panel(
        v_flex()
            .id("remote-ssh-modal-card")
            .w(modal_w)
            .h(modal_h)
            .overflow_hidden()
            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                cx.stop_propagation();
            }),
        palette,
    )
    // Header
    .child(
        h_flex()
            .w_full()
            .min_w_0()
            .px_4()
            .py_3()
            .justify_between()
            .items_center()
            .border_b_1()
            .border_color(palette.border_subtle)
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        Icon::new(LucideIcon::Terminal)
                            .size(palette.icon(16.0))
                            .text_color(palette.accent),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(palette.fonts.lg)
                            .font_weight(gpui_kit::FontWeight::SEMIBOLD)
                            .text_color(palette.text_primary)
                            .child(tr(locale, "Open remote folder via SSH", "通过 SSH 打开远程文件夹")),
                    ),
            )
            .child(
                div().flex_shrink_0().child(
                    icon_button(
                        "remote-ssh-modal-close",
                        LucideIcon::X,
                        ControlSize::Compact,
                        palette,
                    )
                    .on_click(move |_: &ClickEvent, _, cx| {
                        st_close.update(cx, |s, cx| {
                            s.store.remote_ssh_modal.open = false;
                            s.store.remote_ssh_modal.cached_ssh_hosts = None;
                            cx.notify();
                        });
                    }),
                ),
            ),
    )
    // Master-Detail Body
    .child(
        h_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .min_h_0()
            .overflow_hidden()
            .child(left_rail)
            .child(right_pane),
    )
    // Clean Footer (native Switch + Cancel/Open buttons, strict min_w_0 / flex_shrink_0)
    .child(
        h_flex()
            .w_full()
            .min_w_0()
            .px_4()
            .py_3()
            .justify_between()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(palette.border_subtle)
            .bg(palette.bg_surface)
            .rounded_bl(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
            .rounded_br(px(crate::ui::controls::FLOATING_PANEL_INNER_RADIUS))
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(
                        div().flex_shrink_0().child(
                            Switch::new("remote-ssh-tunnel-toggle")
                                .checked(use_tunnel)
                                .on_change(move |checked, _, cx| {
                                    st_tunnel.update(cx, |s, cx| {
                                        s.store.remote_ssh_modal.use_local_llm_tunnel = *checked;
                                        cx.notify();
                                    });
                                }),
                        ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(palette.fonts.xs)
                                    .font_weight(gpui_kit::FontWeight::MEDIUM)
                                    .text_color(palette.text_primary)
                                    .child(tr(locale, "Local Gateway tunnel", "本机 Gateway 隧道")),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .truncate()
                                    .text_size(palette.fonts.micro)
                                    .text_color(palette.text_muted)
                                    .child(tr(
                                        locale,
                                        "API keys stay on this machine only",
                                        "API 密钥仅保留在本机，不写入远端",
                                    )),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap_2()
                    .child(
                        action_button(
                            "remote-ssh-cancel-btn",
                            tr(locale, "Cancel", "取消"),
                            ControlTone::Ghost,
                            ControlSize::Default,
                            palette,
                        )
                        .on_click(move |_, _, cx| {
                            st_cancel.update(cx, |s, cx| {
                                s.store.remote_ssh_modal.open = false;
                                s.store.remote_ssh_modal.cached_ssh_hosts = None;
                                cx.notify();
                            });
                        }),
                    )
                    .child(
                        action_button(
                            "remote-ssh-open-project-btn",
                            tr(locale, "Open remote project", "打开远程项目"),
                            if is_connected {
                                ControlTone::Primary
                            } else {
                                ControlTone::Secondary
                            },
                            ControlSize::Default,
                            palette,
                        )
                        .disabled(!is_connected || modal.loading)
                        .on_click(move |_, _, cx| {
                            let host = host_for_open.read(cx).value().to_string();
                            let path_typed = path_for_open.read(cx).value().to_string();
                            st_open.update(cx, |s, cx| {
                                let chosen = if path_typed.trim().is_empty() {
                                    s.store.remote_ssh_modal.current_path.clone()
                                } else {
                                    path_typed
                                };
                                s.store.remote_ssh_modal.cached_ssh_hosts = None;
                                s.open_remote_ssh_project_live(host, chosen, cx);
                            });
                        }),
                    ),
            ),
    );

    crate::ui::controls::clip_to_window_corners(
        div()
            .id("remote-ssh-modal-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(palette.modal_scrim()),
        window,
        cx,
    )
        .flex()
        .items_center()
        .justify_center()
        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
            st_backdrop.update(cx, |s, cx| {
                s.store.remote_ssh_modal.open = false;
                s.store.remote_ssh_modal.cached_ssh_hosts = None;
                cx.notify();
            });
        })
        .child(motion::animate_modal_card(modal_card, "anim-remote-ssh-modal"))
}

#[allow(dead_code)]
fn _locale_unused(_: Locale) {}
