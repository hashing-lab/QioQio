//! macOS 原生菜单栏托盘图标动画引擎（36×36 `@2x` PNG 预解码 + 单一状态机工作线程）。
//!
//! 设计约束：
//! - 全部 PNG 资源在进程启动时通过 `include_bytes!` 一次性解码进内存，不运行 GIF/SVG 引擎；
//! - 使用 Tauri 2 `TrayIcon::set_icon_with_as_template(Some(img), true)` 原子切换图标与
//!   template 属性，避免 macOS `tray-icon::set_icon` 重置 `isTemplate = false` 导致的深色模式反黑与闪烁；
//! - `Sleeping`、图标隐藏或系统启用 `Reduce Motion` 时 `next_deadline()` 返回 `None`，
//!   工作线程在 `Receiver::recv()` 上无限期阻塞，CPU 占用严格为 0；
//! - 不直接把每秒成千上万个 HTTP/TCP 请求绑定到帧刷新：`Wag` 仅在无流量→有流量的边沿立即触发一次，
//!   随后在持续流量期间按 10~30 秒随机节流播放；`Ears` 强制至少 5 秒冷却且仅响应有意义事件；
//! - `Alert` 动画播完后切至带右下角感叹号的静态 `alert.png`，确保故障未解除前持续可辨识。

use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 托盘高阶运行态模式（由前端持久化的 `menubar` WebView 唯一计算并同步）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TrayMode {
    Active,
    Sleeping,
    Alert,
    Connecting,
}

/// 静态兜底图标。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticIcon {
    Idle,
    Sleep,
    Alert,
}

/// 7 组托盘帧动画剪辑。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationClip {
    Blink,
    Wag,
    Ears,
    Sleep,
    Wake,
    Alert,
    Connecting,
}

impl AnimationClip {
    /// 优先级：状态转换/连接/告警(4) > 动耳朵(3) > 摆尾(2) > 自然眨眼(1)。
    pub const fn priority(self) -> u8 {
        match self {
            Self::Connecting | Self::Alert | Self::Sleep | Self::Wake => 4,
            Self::Ears => 3,
            Self::Wag => 2,
            Self::Blink => 1,
        }
    }

    pub const fn is_looping(self) -> bool {
        matches!(self, Self::Connecting)
    }

    pub const fn end_icon(self) -> StaticIcon {
        match self {
            Self::Sleep => StaticIcon::Sleep,
            Self::Alert => StaticIcon::Alert,
            Self::Blink | Self::Wag | Self::Ears | Self::Wake | Self::Connecting => {
                StaticIcon::Idle
            }
        }
    }
}

/// 当前正在呈现或需要刷新的帧标识（用于去重，避免重复提交 identical frame）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameRef {
    Static(StaticIcon),
    ClipFrame { clip: AnimationClip, index: usize },
}

#[derive(Debug, Clone)]
pub struct DecodedFrame {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone)]
pub struct FrameStep {
    pub frame: DecodedFrame,
    pub duration: Duration,
}

/// 进程启动时一次性预解码的 67 张 36×36 RGBA 托盘帧。
pub struct FrameStore {
    pub idle: DecodedFrame,
    pub sleep_static: DecodedFrame,
    pub alert_static: DecodedFrame,
    pub blink: Vec<FrameStep>,
    pub wag: Vec<FrameStep>,
    pub ears: Vec<FrameStep>,
    pub sleep_clip: Vec<FrameStep>,
    pub wake: Vec<FrameStep>,
    pub alert_clip: Vec<FrameStep>,
    pub connecting: Vec<FrameStep>,
}

fn decode_png(bytes: &[u8], label: &str) -> Result<DecodedFrame, String> {
    let img = tauri::image::Image::from_bytes(bytes)
        .map_err(|e| format!("decode tray png {label}: {e}"))?;
    Ok(DecodedFrame {
        width: img.width(),
        height: img.height(),
        rgba: img.rgba().to_vec(),
    })
}

fn decode_steps(items: &[(&str, &[u8], u64)]) -> Result<Vec<FrameStep>, String> {
    let mut out = Vec::with_capacity(items.len());
    for (label, bytes, duration_ms) in items {
        out.push(FrameStep {
            frame: decode_png(bytes, label)?,
            duration: Duration::from_millis(*duration_ms),
        });
    }
    Ok(out)
}

impl FrameStore {
    pub fn load() -> Result<Self, String> {
        let idle = decode_png(include_bytes!("../icons/tray/idle.png"), "idle.png")?;
        let sleep_static = decode_png(include_bytes!("../icons/tray/sleep.png"), "sleep.png")?;
        let alert_static = decode_png(include_bytes!("../icons/tray/alert.png"), "alert.png")?;

        let blink = decode_steps(&[
            (
                "blink/001.png",
                include_bytes!("../icons/tray/blink/001.png"),
                40,
            ),
            (
                "blink/002.png",
                include_bytes!("../icons/tray/blink/002.png"),
                45,
            ),
            (
                "blink/003.png",
                include_bytes!("../icons/tray/blink/003.png"),
                45,
            ),
            (
                "blink/004.png",
                include_bytes!("../icons/tray/blink/004.png"),
                65,
            ),
            (
                "blink/005.png",
                include_bytes!("../icons/tray/blink/005.png"),
                45,
            ),
            (
                "blink/006.png",
                include_bytes!("../icons/tray/blink/006.png"),
                45,
            ),
            (
                "blink/007.png",
                include_bytes!("../icons/tray/blink/007.png"),
                45,
            ),
            (
                "blink/008.png",
                include_bytes!("../icons/tray/blink/008.png"),
                40,
            ),
        ])?;

        let wag = decode_steps(&[
            (
                "wag/001.png",
                include_bytes!("../icons/tray/wag/001.png"),
                50,
            ),
            (
                "wag/002.png",
                include_bytes!("../icons/tray/wag/002.png"),
                50,
            ),
            (
                "wag/003.png",
                include_bytes!("../icons/tray/wag/003.png"),
                50,
            ),
            (
                "wag/004.png",
                include_bytes!("../icons/tray/wag/004.png"),
                50,
            ),
            (
                "wag/005.png",
                include_bytes!("../icons/tray/wag/005.png"),
                50,
            ),
            (
                "wag/006.png",
                include_bytes!("../icons/tray/wag/006.png"),
                50,
            ),
            (
                "wag/007.png",
                include_bytes!("../icons/tray/wag/007.png"),
                50,
            ),
            (
                "wag/008.png",
                include_bytes!("../icons/tray/wag/008.png"),
                50,
            ),
            (
                "wag/009.png",
                include_bytes!("../icons/tray/wag/009.png"),
                50,
            ),
            (
                "wag/010.png",
                include_bytes!("../icons/tray/wag/010.png"),
                50,
            ),
            (
                "wag/011.png",
                include_bytes!("../icons/tray/wag/011.png"),
                50,
            ),
            (
                "wag/012.png",
                include_bytes!("../icons/tray/wag/012.png"),
                50,
            ),
            (
                "wag/013.png",
                include_bytes!("../icons/tray/wag/013.png"),
                50,
            ),
            (
                "wag/014.png",
                include_bytes!("../icons/tray/wag/014.png"),
                50,
            ),
            (
                "wag/015.png",
                include_bytes!("../icons/tray/wag/015.png"),
                50,
            ),
            (
                "wag/016.png",
                include_bytes!("../icons/tray/wag/016.png"),
                50,
            ),
        ])?;

        let ears = decode_steps(&[
            (
                "ears/001.png",
                include_bytes!("../icons/tray/ears/001.png"),
                50,
            ),
            (
                "ears/002.png",
                include_bytes!("../icons/tray/ears/002.png"),
                50,
            ),
            (
                "ears/003.png",
                include_bytes!("../icons/tray/ears/003.png"),
                50,
            ),
            (
                "ears/004.png",
                include_bytes!("../icons/tray/ears/004.png"),
                50,
            ),
            (
                "ears/005.png",
                include_bytes!("../icons/tray/ears/005.png"),
                50,
            ),
            (
                "ears/006.png",
                include_bytes!("../icons/tray/ears/006.png"),
                50,
            ),
            (
                "ears/007.png",
                include_bytes!("../icons/tray/ears/007.png"),
                50,
            ),
            (
                "ears/008.png",
                include_bytes!("../icons/tray/ears/008.png"),
                50,
            ),
            (
                "ears/009.png",
                include_bytes!("../icons/tray/ears/009.png"),
                50,
            ),
            (
                "ears/010.png",
                include_bytes!("../icons/tray/ears/010.png"),
                50,
            ),
            (
                "ears/011.png",
                include_bytes!("../icons/tray/ears/011.png"),
                50,
            ),
            (
                "ears/012.png",
                include_bytes!("../icons/tray/ears/012.png"),
                50,
            ),
        ])?;

        let sleep_clip = decode_steps(&[
            (
                "sleep/001.png",
                include_bytes!("../icons/tray/sleep/001.png"),
                55,
            ),
            (
                "sleep/002.png",
                include_bytes!("../icons/tray/sleep/002.png"),
                65,
            ),
            (
                "sleep/003.png",
                include_bytes!("../icons/tray/sleep/003.png"),
                75,
            ),
            (
                "sleep/004.png",
                include_bytes!("../icons/tray/sleep/004.png"),
                90,
            ),
            (
                "sleep/005.png",
                include_bytes!("../icons/tray/sleep/005.png"),
                115,
            ),
        ])?;

        let wake = decode_steps(&[
            (
                "wake/001.png",
                include_bytes!("../icons/tray/wake/001.png"),
                65,
            ),
            (
                "wake/002.png",
                include_bytes!("../icons/tray/wake/002.png"),
                75,
            ),
            (
                "wake/003.png",
                include_bytes!("../icons/tray/wake/003.png"),
                85,
            ),
            (
                "wake/004.png",
                include_bytes!("../icons/tray/wake/004.png"),
                85,
            ),
            (
                "wake/005.png",
                include_bytes!("../icons/tray/wake/005.png"),
                90,
            ),
        ])?;

        let alert_clip = decode_steps(&[
            (
                "alert/001.png",
                include_bytes!("../icons/tray/alert/001.png"),
                60,
            ),
            (
                "alert/002.png",
                include_bytes!("../icons/tray/alert/002.png"),
                40,
            ),
            (
                "alert/003.png",
                include_bytes!("../icons/tray/alert/003.png"),
                50,
            ),
            (
                "alert/004.png",
                include_bytes!("../icons/tray/alert/004.png"),
                50,
            ),
            (
                "alert/005.png",
                include_bytes!("../icons/tray/alert/005.png"),
                90,
            ),
            (
                "alert/006.png",
                include_bytes!("../icons/tray/alert/006.png"),
                90,
            ),
            (
                "alert/007.png",
                include_bytes!("../icons/tray/alert/007.png"),
                65,
            ),
            (
                "alert/008.png",
                include_bytes!("../icons/tray/alert/008.png"),
                55,
            ),
            (
                "alert/009.png",
                include_bytes!("../icons/tray/alert/009.png"),
                50,
            ),
            (
                "alert/010.png",
                include_bytes!("../icons/tray/alert/010.png"),
                50,
            ),
        ])?;

        let connecting = decode_steps(&[
            (
                "connecting/001.png",
                include_bytes!("../icons/tray/connecting/001.png"),
                50,
            ),
            (
                "connecting/002.png",
                include_bytes!("../icons/tray/connecting/002.png"),
                50,
            ),
            (
                "connecting/003.png",
                include_bytes!("../icons/tray/connecting/003.png"),
                50,
            ),
            (
                "connecting/004.png",
                include_bytes!("../icons/tray/connecting/004.png"),
                50,
            ),
            (
                "connecting/005.png",
                include_bytes!("../icons/tray/connecting/005.png"),
                50,
            ),
            (
                "connecting/006.png",
                include_bytes!("../icons/tray/connecting/006.png"),
                50,
            ),
            (
                "connecting/007.png",
                include_bytes!("../icons/tray/connecting/007.png"),
                50,
            ),
            (
                "connecting/008.png",
                include_bytes!("../icons/tray/connecting/008.png"),
                50,
            ),
        ])?;

        Ok(Self {
            idle,
            sleep_static,
            alert_static,
            blink,
            wag,
            ears,
            sleep_clip,
            wake,
            alert_clip,
            connecting,
        })
    }

    pub fn resolve(&self, frame_ref: FrameRef) -> &DecodedFrame {
        match frame_ref {
            FrameRef::Static(StaticIcon::Idle) => &self.idle,
            FrameRef::Static(StaticIcon::Sleep) => &self.sleep_static,
            FrameRef::Static(StaticIcon::Alert) => &self.alert_static,
            FrameRef::ClipFrame { clip, index } => {
                let steps = self.steps_for(clip);
                &steps[index.min(steps.len().saturating_sub(1))].frame
            }
        }
    }

    fn steps_for(&self, clip: AnimationClip) -> &[FrameStep] {
        match clip {
            AnimationClip::Blink => &self.blink,
            AnimationClip::Wag => &self.wag,
            AnimationClip::Ears => &self.ears,
            AnimationClip::Sleep => &self.sleep_clip,
            AnimationClip::Wake => &self.wake,
            AnimationClip::Alert => &self.alert_clip,
            AnimationClip::Connecting => &self.connecting,
        }
    }
}

/// 静态时序元数据（纯 const 数据，供测试与 `AnimatorCore` 无需解码 PNG 即可运行）。
pub fn clip_frame_durations(clip: AnimationClip) -> &'static [u64] {
    match clip {
        AnimationClip::Blink => &[40, 45, 45, 65, 45, 45, 45, 40],
        AnimationClip::Wag => &[
            50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50,
        ],
        AnimationClip::Ears => &[50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50, 50],
        AnimationClip::Sleep => &[55, 65, 75, 90, 115],
        AnimationClip::Wake => &[65, 75, 85, 85, 90],
        AnimationClip::Alert => &[60, 40, 50, 50, 90, 90, 65, 55, 50, 50],
        AnimationClip::Connecting => &[50, 50, 50, 50, 50, 50, 50, 50],
    }
}

const BLINK_MIN_SECS: u64 = 20;
const BLINK_MAX_SECS: u64 = 60;
const WAG_MIN_SECS: u64 = 10;
const WAG_MAX_SECS: u64 = 30;
const TRAFFIC_HOLD_SECS: u64 = 6;
const EARS_COOLDOWN_SECS: u64 = 5;
const ALERT_REMINDER_SECS: u64 = 50;

/// 仅允许对值得用户关注的新事件触发 `Ears`；普通重复请求事件直接忽略。
pub fn is_noteworthy_event_kind(kind: &str) -> bool {
    matches!(
        kind.trim(),
        "agent.seen"
            | "launch.updated"
            | "rules.updated"
            | "routing.updated"
            | "endpoints.updated"
            | "capabilities.updated"
            | "ingress.updated"
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlayingState {
    clip: AnimationClip,
    frame_idx: usize,
    next_frame_at: Instant,
}

#[derive(Debug, Clone)]
struct XorShift64(u64);

impl XorShift64 {
    fn from_clock() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x9E37_79B9_7F4A_7C15);
        Self(nanos ^ 0xA076_1D64_78BD_642F)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = if self.0 == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            self.0
        };
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn range_secs(&mut self, min_secs: u64, max_secs: u64) -> Duration {
        debug_assert!(max_secs >= min_secs);
        let span = max_secs - min_secs + 1;
        let offset = self.next_u64() % span;
        Duration::from_secs(min_secs + offset)
    }
}

/// 纯确定性托盘动画调度状态机（接收注入的 `Instant`，可在单元测试中零延时全覆盖验证）。
pub struct AnimatorCore {
    mode: TrayMode,
    visible: bool,
    reduce_motion: bool,
    playing: Option<PlayingState>,
    desired_frame: FrameRef,
    emitted_frame: Option<FrameRef>,
    next_blink_at: Option<Instant>,
    traffic_active_until: Option<Instant>,
    next_wag_at: Option<Instant>,
    last_ears_at: Option<Instant>,
    next_alert_reminder_at: Option<Instant>,
    rng: XorShift64,
}

impl AnimatorCore {
    pub fn new(visible: bool, now: Instant) -> Self {
        Self::with_seed(visible, now, XorShift64::from_clock().next_u64())
    }

    pub fn with_seed(visible: bool, now: Instant, seed: u64) -> Self {
        let mut core = Self {
            mode: TrayMode::Connecting,
            visible,
            reduce_motion: false,
            playing: None,
            desired_frame: FrameRef::Static(StaticIcon::Idle),
            emitted_frame: None,
            next_blink_at: None,
            traffic_active_until: None,
            next_wag_at: None,
            last_ears_at: None,
            next_alert_reminder_at: None,
            rng: XorShift64(seed),
        };
        if visible {
            core.start_clip(AnimationClip::Connecting, now);
            let _ = core.take_pending_frame();
        }
        core
    }

    pub fn mode(&self) -> TrayMode {
        self.mode
    }

    pub fn playing_clip(&self) -> Option<AnimationClip> {
        self.playing.map(|p| p.clip)
    }

    pub fn desired_frame(&self) -> FrameRef {
        self.desired_frame
    }

    pub fn reduce_motion(&self) -> bool {
        self.reduce_motion
    }

    pub fn sync_state(
        &mut self,
        next_mode: TrayMode,
        reduce_motion: bool,
        now: Instant,
    ) -> Option<FrameRef> {
        if self.reduce_motion != reduce_motion {
            self.set_reduce_motion(reduce_motion, now);
        }
        if self.mode != next_mode {
            self.set_mode(next_mode, now);
        }
        self.take_pending_frame()
    }

    pub fn set_visible(&mut self, visible: bool, now: Instant) -> Option<FrameRef> {
        if self.visible == visible {
            return None;
        }
        self.visible = visible;
        if !visible {
            self.playing = None;
            self.next_blink_at = None;
            self.next_wag_at = None;
            self.traffic_active_until = None;
            self.next_alert_reminder_at = None;
            return None;
        }
        // 重新显示时刷新当前态，并强制发出一帧同步（可能隐藏期间状态变化）
        self.emitted_frame = None;
        if self.reduce_motion {
            self.set_static_frame(static_icon_for_mode(self.mode));
        } else {
            match self.mode {
                TrayMode::Connecting => self.start_clip(AnimationClip::Connecting, now),
                TrayMode::Sleeping => self.set_static_frame(StaticIcon::Sleep),
                TrayMode::Alert => {
                    self.set_static_frame(StaticIcon::Alert);
                    self.next_alert_reminder_at =
                        Some(now + Duration::from_secs(ALERT_REMINDER_SECS));
                }
                TrayMode::Active => {
                    self.set_static_frame(StaticIcon::Idle);
                    self.schedule_next_blink(now);
                }
            }
        }
        self.take_pending_frame()
    }

    pub fn on_tray_click(&mut self, now: Instant) -> Option<FrameRef> {
        if !self.visible || self.reduce_motion || self.mode != TrayMode::Active {
            return None;
        }
        // 其他动画播放期间不打断，也不覆盖
        if self.playing.is_some() {
            return None;
        }
        self.start_clip(AnimationClip::Blink, now);
        self.schedule_next_blink(now);
        self.take_pending_frame()
    }

    pub fn on_traffic(&mut self, now: Instant) -> Option<FrameRef> {
        if !self.visible || self.reduce_motion || self.mode != TrayMode::Active {
            return None;
        }
        let was_active = self.traffic_active_until.is_some_and(|until| now < until);
        self.traffic_active_until = Some(now + Duration::from_secs(TRAFFIC_HOLD_SECS));

        if !was_active {
            // 无流量 -> 有流量边沿：如当前未在播放同等或更高优先级动画，则立即轻轻摆尾一次
            let blocked_by_priority = self
                .playing
                .is_some_and(|p| p.clip.priority() >= AnimationClip::Wag.priority());
            if !blocked_by_priority {
                self.start_clip(AnimationClip::Wag, now);
            }
            self.schedule_next_wag(now);
        } else if self.next_wag_at.is_none() {
            self.schedule_next_wag(now);
        }

        self.take_pending_frame()
    }

    pub fn on_event(&mut self, kind: &str, now: Instant) -> Option<FrameRef> {
        if !self.visible
            || self.reduce_motion
            || self.mode != TrayMode::Active
            || !is_noteworthy_event_kind(kind)
        {
            return None;
        }
        if self.last_ears_at.is_some_and(|prev| {
            now.saturating_duration_since(prev) < Duration::from_secs(EARS_COOLDOWN_SECS)
        }) {
            return None;
        }
        let blocked_by_priority = self
            .playing
            .is_some_and(|p| p.clip.priority() >= AnimationClip::Ears.priority());
        if blocked_by_priority {
            return None;
        }
        self.last_ears_at = Some(now);
        self.start_clip(AnimationClip::Ears, now);
        self.take_pending_frame()
    }

    pub fn tick(&mut self, now: Instant) -> Option<FrameRef> {
        if !self.visible || self.reduce_motion {
            return None;
        }

        if let Some(mut playing) = self.playing
            && now >= playing.next_frame_at
        {
            let durations = clip_frame_durations(playing.clip);
            let next_idx = playing.frame_idx + 1;
            if next_idx < durations.len() {
                playing.frame_idx = next_idx;
                playing.next_frame_at = now + Duration::from_millis(durations[next_idx]);
                self.playing = Some(playing);
                self.desired_frame = FrameRef::ClipFrame {
                    clip: playing.clip,
                    index: next_idx,
                };
            } else if playing.clip.is_looping() {
                playing.frame_idx = 0;
                playing.next_frame_at = now + Duration::from_millis(durations[0]);
                self.playing = Some(playing);
                self.desired_frame = FrameRef::ClipFrame {
                    clip: playing.clip,
                    index: 0,
                };
            } else {
                self.playing = None;
                let end_icon = match self.mode {
                    TrayMode::Alert => StaticIcon::Alert,
                    TrayMode::Sleeping => StaticIcon::Sleep,
                    TrayMode::Active | TrayMode::Connecting => playing.clip.end_icon(),
                };
                self.set_static_frame(end_icon);
                if self.mode == TrayMode::Active && self.next_blink_at.is_none() {
                    self.schedule_next_blink(now);
                }
            }
        }

        if self.playing.is_none() {
            match self.mode {
                TrayMode::Active => {
                    let traffic_active = self.traffic_active_until.is_some_and(|until| now < until);
                    if !traffic_active {
                        self.traffic_active_until = None;
                        self.next_wag_at = None;
                    }
                    if traffic_active && self.next_wag_at.is_some_and(|at| now >= at) {
                        self.start_clip(AnimationClip::Wag, now);
                        self.schedule_next_wag(now);
                    } else if self.next_blink_at.is_some_and(|at| now >= at) {
                        self.start_clip(AnimationClip::Blink, now);
                        self.schedule_next_blink(now);
                    }
                }
                TrayMode::Alert => {
                    if self.next_alert_reminder_at.is_some_and(|at| now >= at) {
                        self.start_clip(AnimationClip::Alert, now);
                        self.next_alert_reminder_at =
                            Some(now + Duration::from_secs(ALERT_REMINDER_SECS));
                    }
                }
                TrayMode::Sleeping => {
                    // 静态休眠中不安排任何后续定时器
                }
                TrayMode::Connecting => {
                    self.start_clip(AnimationClip::Connecting, now);
                }
            }
        }

        self.take_pending_frame()
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        if !self.visible || self.reduce_motion {
            return None;
        }
        if let Some(playing) = self.playing {
            return Some(playing.next_frame_at);
        }
        match self.mode {
            TrayMode::Sleeping => None,
            TrayMode::Connecting => None,
            TrayMode::Alert => self.next_alert_reminder_at,
            TrayMode::Active => {
                let mut earliest = self.next_blink_at;
                if let Some(wag_at) = self.next_wag_at {
                    earliest = Some(earliest.map_or(wag_at, |e| e.min(wag_at)));
                }
                if let Some(until) = self.traffic_active_until {
                    earliest = Some(earliest.map_or(until, |e| e.min(until)));
                }
                earliest
            }
        }
    }

    fn set_reduce_motion(&mut self, enabled: bool, now: Instant) {
        self.reduce_motion = enabled;
        if !self.visible {
            return;
        }
        if enabled {
            self.playing = None;
            self.clear_ambient_timers();
            self.set_static_frame(static_icon_for_mode(self.mode));
        } else {
            match self.mode {
                TrayMode::Connecting => self.start_clip(AnimationClip::Connecting, now),
                TrayMode::Sleeping => self.set_static_frame(StaticIcon::Sleep),
                TrayMode::Alert => {
                    self.set_static_frame(StaticIcon::Alert);
                    self.next_alert_reminder_at =
                        Some(now + Duration::from_secs(ALERT_REMINDER_SECS));
                }
                TrayMode::Active => {
                    self.set_static_frame(StaticIcon::Idle);
                    self.schedule_next_blink(now);
                }
            }
        }
    }

    fn set_mode(&mut self, next_mode: TrayMode, now: Instant) {
        let prev_mode = self.mode;
        self.mode = next_mode;

        if !self.visible {
            return;
        }

        if self.reduce_motion {
            self.playing = None;
            self.clear_ambient_timers();
            self.set_static_frame(static_icon_for_mode(next_mode));
            return;
        }

        match next_mode {
            TrayMode::Connecting => {
                self.clear_ambient_timers();
                self.start_clip(AnimationClip::Connecting, now);
            }
            TrayMode::Sleeping => {
                self.clear_ambient_timers();
                self.start_clip(AnimationClip::Sleep, now);
            }
            TrayMode::Alert => {
                self.clear_ambient_timers();
                self.start_clip(AnimationClip::Alert, now);
                self.next_alert_reminder_at = Some(now + Duration::from_secs(ALERT_REMINDER_SECS));
            }
            TrayMode::Active => {
                self.next_alert_reminder_at = None;
                self.schedule_next_blink(now);
                if matches!(
                    prev_mode,
                    TrayMode::Sleeping | TrayMode::Connecting | TrayMode::Alert
                ) {
                    self.start_clip(AnimationClip::Wake, now);
                } else {
                    self.set_static_frame(StaticIcon::Idle);
                }
            }
        }
    }

    fn start_clip(&mut self, clip: AnimationClip, now: Instant) {
        let durations = clip_frame_durations(clip);
        self.playing = Some(PlayingState {
            clip,
            frame_idx: 0,
            next_frame_at: now + Duration::from_millis(durations[0]),
        });
        self.desired_frame = FrameRef::ClipFrame { clip, index: 0 };
    }

    fn set_static_frame(&mut self, icon: StaticIcon) {
        self.playing = None;
        self.desired_frame = FrameRef::Static(icon);
    }

    fn clear_ambient_timers(&mut self) {
        self.next_blink_at = None;
        self.traffic_active_until = None;
        self.next_wag_at = None;
        self.next_alert_reminder_at = None;
    }

    fn schedule_next_blink(&mut self, now: Instant) {
        self.next_blink_at = Some(now + self.rng.range_secs(BLINK_MIN_SECS, BLINK_MAX_SECS));
    }

    fn schedule_next_wag(&mut self, now: Instant) {
        self.next_wag_at = Some(now + self.rng.range_secs(WAG_MIN_SECS, WAG_MAX_SECS));
    }

    fn take_pending_frame(&mut self) -> Option<FrameRef> {
        if self.emitted_frame == Some(self.desired_frame) {
            return None;
        }
        self.emitted_frame = Some(self.desired_frame);
        Some(self.desired_frame)
    }
}

const fn static_icon_for_mode(mode: TrayMode) -> StaticIcon {
    match mode {
        TrayMode::Active | TrayMode::Connecting => StaticIcon::Idle,
        TrayMode::Sleeping => StaticIcon::Sleep,
        TrayMode::Alert => StaticIcon::Alert,
    }
}

enum AnimatorCmd {
    SyncState { mode: TrayMode, reduce_motion: bool },
    SetVisible(bool),
    NotifyTraffic,
    NotifyEvent(String),
    TrayClick,
}

/// 托管 macOS 原生菜单栏托盘动画后台线程的句柄（注册于 Tauri `manage`）。
pub struct TrayAnimator {
    tx: Sender<AnimatorCmd>,
}

impl TrayAnimator {
    pub fn start(
        app: tauri::AppHandle,
        tray_id: &'static str,
        initial_visible: bool,
    ) -> Result<Self, String> {
        let store = FrameStore::load()?;
        let (tx, rx) = mpsc::channel::<AnimatorCmd>();

        std::thread::Builder::new()
            .name("qioqio-tray-animator".to_string())
            .spawn(move || {
                let mut core = AnimatorCore::new(initial_visible, Instant::now());
                if initial_visible {
                    apply_frame(&app, tray_id, &store, core.desired_frame());
                }

                loop {
                    let cmd_opt = match core.next_deadline() {
                        None => match rx.recv() {
                            Ok(cmd) => Some(cmd),
                            Err(_) => break,
                        },
                        Some(deadline) => {
                            let wait = deadline.saturating_duration_since(Instant::now());
                            match rx.recv_timeout(wait) {
                                Ok(cmd) => Some(cmd),
                                Err(RecvTimeoutError::Timeout) => None,
                                Err(RecvTimeoutError::Disconnected) => break,
                            }
                        }
                    };

                    let now = Instant::now();
                    let mut pending = match cmd_opt {
                        Some(AnimatorCmd::SyncState {
                            mode,
                            reduce_motion,
                        }) => core.sync_state(mode, reduce_motion, now),
                        Some(AnimatorCmd::SetVisible(v)) => core.set_visible(v, now),
                        Some(AnimatorCmd::NotifyTraffic) => core.on_traffic(now),
                        Some(AnimatorCmd::NotifyEvent(kind)) => core.on_event(&kind, now),
                        Some(AnimatorCmd::TrayClick) => core.on_tray_click(now),
                        None => core.tick(now),
                    };

                    // 排空同批已到达的指令，避免多帧背靠背抖动
                    while let Ok(next_cmd) = rx.try_recv() {
                        let now_drain = Instant::now();
                        let next_frame = match next_cmd {
                            AnimatorCmd::SyncState {
                                mode,
                                reduce_motion,
                            } => core.sync_state(mode, reduce_motion, now_drain),
                            AnimatorCmd::SetVisible(v) => core.set_visible(v, now_drain),
                            AnimatorCmd::NotifyTraffic => core.on_traffic(now_drain),
                            AnimatorCmd::NotifyEvent(kind) => core.on_event(&kind, now_drain),
                            AnimatorCmd::TrayClick => core.on_tray_click(now_drain),
                        };
                        if next_frame.is_some() {
                            pending = next_frame;
                        }
                    }

                    if let Some(frame_ref) = pending {
                        apply_frame(&app, tray_id, &store, frame_ref);
                    }
                }
            })
            .map_err(|e| format!("spawn tray animator thread: {e}"))?;

        Ok(Self { tx })
    }

    pub fn sync_state(&self, mode: TrayMode, reduce_motion: bool) {
        let _ = self.tx.send(AnimatorCmd::SyncState {
            mode,
            reduce_motion,
        });
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.tx.send(AnimatorCmd::SetVisible(visible));
    }

    pub fn notify_traffic(&self) {
        let _ = self.tx.send(AnimatorCmd::NotifyTraffic);
    }

    pub fn notify_event(&self, kind: String) {
        if is_noteworthy_event_kind(&kind) {
            let _ = self.tx.send(AnimatorCmd::NotifyEvent(kind));
        }
    }

    pub fn on_tray_click(&self) {
        let _ = self.tx.send(AnimatorCmd::TrayClick);
    }
}

fn apply_frame(app: &tauri::AppHandle, tray_id: &str, store: &FrameStore, frame_ref: FrameRef) {
    let Some(tray) = app.tray_by_id(tray_id) else {
        return;
    };
    let decoded = store.resolve(frame_ref);
    let image = tauri::image::Image::new(&decoded.rgba, decoded.width, decoded.height);
    // 必须使用原子 set_icon_with_as_template(..., true)，否则 macOS tray-icon::set_icon 会重置 isTemplate=false
    let _ = tray.set_icon_with_as_template(Some(image), true);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn advance_clip_to_end(
        core: &mut AnimatorCore,
        mut now: Instant,
        step_limit: usize,
    ) -> Instant {
        for _ in 0..step_limit {
            if core.playing_clip().is_none() {
                break;
            }
            if let Some(deadline) = core.next_deadline() {
                now = deadline;
                let _ = core.tick(now);
            } else {
                break;
            }
        }
        now
    }

    #[test]
    fn loads_all_67_tray_frames_at_36x36_rgba() {
        let store = FrameStore::load().expect("all 67 PNG frames must decode cleanly");
        for (name, frame) in [
            ("idle", &store.idle),
            ("sleep", &store.sleep_static),
            ("alert", &store.alert_static),
        ] {
            assert_eq!(frame.width, 36, "{name} width");
            assert_eq!(frame.height, 36, "{name} height");
            assert_eq!(frame.rgba.len(), 36 * 36 * 4, "{name} rgba bytes");
        }
        assert_eq!(store.blink.len(), 8);
        assert_eq!(store.wag.len(), 16);
        assert_eq!(store.ears.len(), 12);
        assert_eq!(store.sleep_clip.len(), 5);
        assert_eq!(store.wake.len(), 5);
        assert_eq!(store.alert_clip.len(), 10);
        assert_eq!(store.connecting.len(), 8);
    }

    #[test]
    fn connecting_loops_and_transitions_cleanly_to_wake_alert_or_sleep() {
        let t0 = Instant::now();
        let mut core = AnimatorCore::with_seed(true, t0, 42);
        assert_eq!(core.mode(), TrayMode::Connecting);
        assert_eq!(core.playing_clip(), Some(AnimationClip::Connecting));

        // 走完 8 帧后应循环回第 0 帧
        let mut t = t0;
        for idx in 1..=8 {
            t = core.next_deadline().unwrap();
            let frame = core.tick(t).unwrap();
            assert_eq!(
                frame,
                FrameRef::ClipFrame {
                    clip: AnimationClip::Connecting,
                    index: idx % 8
                }
            );
        }

        // Connecting -> Active: 先播放 Wake，完成后进入静态 Idle
        assert_eq!(
            core.sync_state(TrayMode::Active, false, t),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Wake,
                index: 0
            })
        );
        t = advance_clip_to_end(&mut core, t, 10);
        assert_eq!(core.playing_clip(), None);
        assert_eq!(core.desired_frame(), FrameRef::Static(StaticIcon::Idle));

        // Active -> Alert: 播放 Alert，完成后定格静态带感叹号图标
        assert_eq!(
            core.sync_state(TrayMode::Alert, false, t),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Alert,
                index: 0
            })
        );
        t = advance_clip_to_end(&mut core, t, 15);
        assert_eq!(core.playing_clip(), None);
        assert_eq!(core.desired_frame(), FrameRef::Static(StaticIcon::Alert));

        // 持续处于 Alert 50s 后会触发一次间歇提醒，播完再回静态 Alert
        let reminder_at = core.next_deadline().unwrap();
        assert!(reminder_at.duration_since(t) >= Duration::from_secs(49));
        let reminded = core.tick(reminder_at);
        assert_eq!(
            reminded,
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Alert,
                index: 0
            })
        );
        t = advance_clip_to_end(&mut core, reminder_at, 15);
        assert_eq!(core.desired_frame(), FrameRef::Static(StaticIcon::Alert));

        // Alert -> Sleeping: 播放 Sleep，结束后进入静态 Sleep 且不再有定时器
        core.sync_state(TrayMode::Sleeping, false, t);
        assert_eq!(core.playing_clip(), Some(AnimationClip::Sleep));
        let _ = advance_clip_to_end(&mut core, t, 10);
        assert_eq!(core.playing_clip(), None);
        assert_eq!(core.desired_frame(), FrameRef::Static(StaticIcon::Sleep));
        assert_eq!(core.next_deadline(), None);
    }

    #[test]
    fn blink_triggers_on_click_and_ambient_timer_without_traffic() {
        let t0 = Instant::now();
        let mut core = AnimatorCore::with_seed(true, t0, 77);
        core.sync_state(TrayMode::Active, false, t0);
        let mut t = advance_clip_to_end(&mut core, t0, 10);
        assert_eq!(core.desired_frame(), FrameRef::Static(StaticIcon::Idle));

        // 零流量下定时器应在 20..=60s 之间
        let blink_at = core.next_deadline().expect("active mode schedules blink");
        let delta = blink_at.duration_since(t);
        assert!(delta >= Duration::from_secs(20) && delta <= Duration::from_secs(60));
        assert_eq!(
            core.tick(blink_at),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Blink,
                index: 0
            })
        );
        t = advance_clip_to_end(&mut core, blink_at, 12);
        assert_eq!(core.desired_frame(), FrameRef::Static(StaticIcon::Idle));

        // 点击菜单栏图标也应触发自然眨眼（其他动画播放中不触发）
        assert_eq!(
            core.on_tray_click(t),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Blink,
                index: 0
            })
        );
        assert_eq!(core.on_tray_click(t + Duration::from_millis(10)), None);
    }

    #[test]
    fn wag_edge_triggers_throttles_sustained_traffic_and_stops_when_idle() {
        let t0 = Instant::now();
        let mut core = AnimatorCore::with_seed(true, t0, 99);
        core.sync_state(TrayMode::Active, false, t0);
        let t = advance_clip_to_end(&mut core, t0, 10);

        // 先由无流量变为有流量 -> 立即触发 Wag
        assert_eq!(
            core.on_traffic(t),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Wag,
                index: 0
            })
        );
        // 高频连续请求到来时不打断、不重播 Wag
        assert_eq!(core.on_traffic(t + Duration::from_millis(20)), None);
        let t_after_wag = advance_clip_to_end(&mut core, t, 20);
        assert_eq!(core.playing_clip(), None);

        // 在 6 秒持续期内再次收到请求也不重放，直到下一次 10~30s 随机摆尾窗口
        assert_eq!(core.on_traffic(t_after_wag + Duration::from_secs(1)), None);
        assert_eq!(core.playing_clip(), None);

        // 超过 6 秒无请求后再来一次 tick -> 清除流量活跃态
        let t_idle = t_after_wag + Duration::from_secs(8);
        let _ = core.tick(t_idle);
        // 再次由无流量变有流量 -> 又能立即触发 Wag
        assert_eq!(
            core.on_traffic(t_idle),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Wag,
                index: 0
            })
        );
    }

    #[test]
    fn priority_preemption_and_ears_cooldown_work_as_specified() {
        let t0 = Instant::now();
        let mut core = AnimatorCore::with_seed(true, t0, 123);
        core.sync_state(TrayMode::Active, false, t0);
        let t = advance_clip_to_end(&mut core, t0, 10);

        // Blink 进行中，Ears 抢占 Blink
        core.on_tray_click(t);
        assert_eq!(core.playing_clip(), Some(AnimationClip::Blink));
        assert_eq!(
            core.on_event("agent.seen", t + Duration::from_millis(20)),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Ears,
                index: 0
            })
        );

        // Ears 播完后 5 秒冷却内普通事件不再触发，且普通请求主题不触发
        let t2 = advance_clip_to_end(&mut core, t + Duration::from_millis(20), 20);
        assert_eq!(
            core.on_event("request.started", t2 + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            core.on_event("rules.updated", t2 + Duration::from_secs(2)),
            None
        );

        // 超过 5 秒冷却后能再次触发 Ears，且 Wag 播放中也会被 Ears 抢占
        let t3 = t + Duration::from_secs(6);
        let _ = core.tick(t3);
        assert_eq!(
            core.on_traffic(t3),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Wag,
                index: 0
            })
        );
        assert_eq!(
            core.on_event("rules.updated", t3 + Duration::from_millis(20)),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Ears,
                index: 0
            })
        );

        // 优先级 4 (Alert/Sleep) 抢占 Ears
        assert_eq!(
            core.sync_state(TrayMode::Alert, false, t3 + Duration::from_millis(30)),
            Some(FrameRef::ClipFrame {
                clip: AnimationClip::Alert,
                index: 0
            })
        );
    }

    #[test]
    fn reduce_motion_and_hidden_tray_stop_all_timers() {
        let t0 = Instant::now();
        let mut core = AnimatorCore::with_seed(true, t0, 55);
        assert_eq!(core.playing_clip(), Some(AnimationClip::Connecting));

        // 开启 Reduce Motion：立即终止播放，切至静态 Idle（Active/Connecting -> Idle），deadline=None
        assert_eq!(
            core.sync_state(TrayMode::Active, true, t0),
            Some(FrameRef::Static(StaticIcon::Idle))
        );
        assert_eq!(core.playing_clip(), None);
        assert_eq!(core.next_deadline(), None);
        assert_eq!(core.on_tray_click(t0), None);
        assert_eq!(core.on_traffic(t0), None);
        assert_eq!(core.on_event("agent.seen", t0), None);

        // Alert 与 Sleeping 在 Reduce Motion 下均保持各自静态图标且零定时器
        assert_eq!(
            core.sync_state(TrayMode::Alert, true, t0),
            Some(FrameRef::Static(StaticIcon::Alert))
        );
        assert_eq!(core.next_deadline(), None);
        assert_eq!(
            core.sync_state(TrayMode::Sleeping, true, t0),
            Some(FrameRef::Static(StaticIcon::Sleep))
        );
        assert_eq!(core.next_deadline(), None);

        // 隐藏托盘图标后也停止全部定时器
        core.sync_state(TrayMode::Active, false, t0);
        core.set_visible(false, t0);
        assert_eq!(core.next_deadline(), None);
        assert_eq!(core.on_tray_click(t0), None);
    }
}
