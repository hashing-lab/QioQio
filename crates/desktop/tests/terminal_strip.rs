//! Render only the drawer, never the live shell controller that starts a PTY.
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AppContext as _, Context, Entity, FocusHandle, IntoElement, Render, ScrollHandle, Window,
    WindowOptions, px,
};
use qioqio_desktop::domain::ResolvedTheme;
use qioqio_desktop::infra::{logging::TracingRingBuffer, terminal::line_plain_text};
use qioqio_desktop::state::{AppState, DesktopStore};
use qioqio_desktop::theme::{DesktopPalette, apply_desktop_theme};
use qioqio_desktop::ui::terminal_drawer::render_terminal_drawer;

struct Drawer {
    state: Entity<AppState>,
    focus: FocusHandle,
    grid: ScrollHandle,
    tabs: ScrollHandle,
    theme: ResolvedTheme,
}

impl Render for Drawer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render_terminal_drawer(
            &self.state,
            &self.focus,
            &self.grid,
            &self.tabs,
            &DesktopPalette::for_resolved(self.theme),
            window,
            cx,
        )
        .into_any_element()
    }
}

#[gpui_kit::test]
fn terminal_drawer_strip_and_prompt(cx: &mut gpui_kit::TestAppContext) {
    cx.background_executor.allow_parking();
    let tmp = tempfile::tempdir().unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let mut store = DesktopStore::bootstrap(
        runtime.into(),
        tmp.path().join("desktop.toml"),
        tmp.path().join("desktop.sqlite"),
        true,
        TracingRingBuffer::new(),
    );
    store.config.auto_start_daemon = false;
    store.disable_auto_acp_probe = true;
    store.terminal_open = true;
    store.terminals.truncate(1);
    store.active_terminal_idx = 0;
    let term = &mut store.terminals[0];
    term.title = "zsh".into();
    term.resize(48, 5);
    term.clear();
    term.feed_bytes(b"$ prompt\r\n\r\n$ ");
    let snap = term.snapshot_viewport(0);
    assert_eq!(line_plain_text(&snap.lines[0]).trim_end(), "$ prompt");
    assert!(line_plain_text(&snap.lines[1]).trim().is_empty());
    assert_eq!(term.cursor_position(), (2, 2));
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_desktop_theme(store.config.theme_mode, cx);
    });
    let state = cx.new(|_| AppState::new(store));
    let open_task = cx.update(|cx| {
        gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
            cx.new(|cx| Drawer {
                state,
                focus: cx.focus_handle(),
                grid: ScrollHandle::new(),
                tabs: ScrollHandle::new(),
                theme: ResolvedTheme::Light,
            })
        })
    });
    cx.run_until_parked();
    let (handle, view) = futures::executor::block_on(open_task).unwrap();
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        let grid = view.read(cx).grid.clone();
        let tabs = view.read(cx).tabs.clone();
        let state = view.read(cx).state.clone();
        let first = grid.bounds_for_item(0).unwrap();
        assert_eq!(first.origin.y - grid.bounds().origin.y, px(4.));
        assert_eq!(
            grid.bounds_for_item(2).unwrap().origin.y,
            first.origin.y + first.size.height * 2.
        );
        assert!(window.find("term-tab-0").visible());
        assert!(window.find("term-tab-close-0").visible());
        let close_bounds = window.find("term-tab-close-0").bounds();
        let tab_bounds = window.find("term-tab-0").bounds();
        for target in ["term-tab-close-0", "term-drawer-hide"] {
            window.hover(target, cx);
            window.render_frame(cx);
            assert_eq!(window.find("term-tab-close-0").bounds(), close_bounds);
            assert_eq!(window.find("term-tab-0").bounds(), tab_bounds);
            let store = &state.read(cx).store;
            assert!(store.terminal_open);
            assert_eq!(store.active_terminal_idx, 0);
            let snap = store.terminals[0].snapshot_viewport(0);
            assert_eq!(line_plain_text(&snap.lines[0]).trim_end(), "$ prompt");
            assert_eq!(store.terminals[0].cursor_position(), (2, 2));
        }
        let original = state.read(cx).store.terminals[0].id.clone();
        window.click("term-drawer-hide", cx);
        assert!(!state.read(cx).store.terminal_open);
        assert_eq!(state.read(cx).store.terminals[0].id, original);
        state.update(cx, |s, _| s.store.terminal_open = true);
        window.render_frame(cx);
        window.click("term-tab-close-0", cx);
        {
            let store = &state.read(cx).store;
            assert!(!store.terminal_open);
            assert_eq!(store.terminals.len(), 1);
            assert_eq!(store.active_terminal_idx, 0);
            let fresh = &store.terminals[0];
            assert_ne!(fresh.id, original);
            assert!(!fresh.has_live_pty());
            assert!(fresh.plain_text_snapshot().is_empty());
        }

        // There is no shell controller in this fixture: reopening remains idle.
        state.update(cx, |s, _| s.store.terminal_open = true);
        window.render_frame(cx);
        let fresh_id = state.read(cx).store.terminals[0].id.clone();
        let position = window.find("term-tab-0").bounds().center();
        use gpui_kit::{MouseButton, MouseDownEvent, MouseUpEvent, PlatformInput};
        window.dispatch_event(
            PlatformInput::MouseDown(MouseDownEvent {
                button: MouseButton::Middle,
                position,
                modifiers: Default::default(),
                click_count: 1,
                first_mouse: false,
            }),
            cx,
        );
        window.dispatch_event(
            PlatformInput::MouseUp(MouseUpEvent {
                button: MouseButton::Middle,
                position,
                modifiers: Default::default(),
                click_count: 1,
            }),
            cx,
        );
        assert!(!state.read(cx).store.terminal_open);
        assert_ne!(state.read(cx).store.terminals[0].id, fresh_id);
        state.update(cx, |s, _| {
            let store = &mut s.store;
            store.terminal_open = true;
            store.add_terminal_tab();
            store.add_terminal_tab();
            store.active_terminal_idx = 1;
            store.terminals[1].feed_bytes(b"active terminal output");
            let active = store.terminals[1].id.clone();
            let later = store.terminals[2].id.clone();
            let cursor = store.terminals[1].cursor_position();
            store.close_terminal_tab(2);
            assert!(store.terminals.iter().all(|term| term.id != later));
            assert_eq!(store.terminals[store.active_terminal_idx].id, active);
            store.close_terminal_tab(0);
            let survivor = &store.terminals[store.active_terminal_idx];
            assert_eq!(survivor.id, active);
            assert_eq!(survivor.cursor_position(), cursor);
            assert!(survivor.plain_text_snapshot().contains("active terminal output"));
            assert!(store.terminal_open);
            assert_eq!(store.terminals.len(), 1);
            assert_eq!(store.active_terminal_idx, 0);
        });
        window.render_frame(cx);
        let add = window.find("term-add-tab").bounds();
        let hide = window.find("term-drawer-hide").bounds();
        state.update(cx, |s, _| {
            for _ in 0..32 {
                s.store.add_terminal_tab();
            }
        });
        view.update(cx, |v, cx| {
            v.theme = ResolvedTheme::Night;
            cx.notify();
        });
        tabs.scroll_to_item(32);
        window.render_frame(cx);
        window.render_frame(cx);
        assert!(tabs.max_offset().x > px(0.) && tabs.offset().x < px(0.));
        assert_eq!(add, window.find("term-add-tab").bounds());
        assert_eq!(hide, window.find("term-drawer-hide").bounds());
        assert!(tabs.bounds().right() <= add.origin.x);
        let last = window.find("term-tab-close-32").bounds();
        assert!(last.right() <= tabs.bounds().right() && last.origin.x >= tabs.bounds().origin.x);
        // Real wheel input must pass through the edge-fade layer, while
        // leaving the active terminal and fixed toolbar controls untouched.
        use gpui_kit::{InputEvent as _, ScrollDelta, ScrollEvent, point};
        let active = {
            let store = &state.read(cx).store;
            store.terminals[store.active_terminal_idx].id.clone()
        };
        let right_offset = tabs.offset();
        let wheel = |window: &mut Window, cx: &mut gpui_kit::App, dy: f32| {
            window.dispatch_event(
                ScrollEvent {
                    position: point(tabs.bounds().right() - px(8.), tabs.bounds().center().y),
                    delta: ScrollDelta::Lines(point(0., dy)),
                    ..Default::default()
                }.to_platform_input(),
                cx,
            );
            window.render_frame(cx);
        };
        wheel(window, cx, 500.);
        assert_eq!(tabs.offset().x, px(0.));
        assert!(window.find("term-tab-close-0").visible());
        wheel(window, cx, -500.);
        assert_eq!(tabs.offset(), right_offset);
        assert!(window.find("term-tab-close-32").visible());
        assert_eq!(add, window.find("term-add-tab").bounds());
        assert_eq!(hide, window.find("term-drawer-hide").bounds());
        let store = &state.read(cx).store;
        assert_eq!(store.terminals[store.active_terminal_idx].id, active);
        assert!(
            state
                .read(cx)
                .store
                .terminals
                .iter()
                .all(|term| !term.has_live_pty())
        );
    })
    .unwrap();
}
