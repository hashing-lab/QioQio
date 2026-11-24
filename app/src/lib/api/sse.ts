/**
 * Runtime Event SSE 通道（00-api-contract.md §3.12 / 08_STAGE_7 D+E）。
 *
 * - `GET /api/events`（Accept: text/event-stream），每事件 `event: runtime` + `data: <RuntimeEvent>`；
 * - 心跳 15s：超过 45s 无字节视为断流，主动重连；
 * - 断线用 `Last-Event-ID` 头续传，重连退避 1s→15s（带抖动）；
 * - 传输层经 `@/lib/api/bridge`（token 注入或宿主自定义流），前端不持有 18082 裸连权限以外的网络能力。
 *
 * 只分发「真实可观测」事件；不区分事件真伪的责任在 daemon（前端不伪造事件）。
 */

import { eventStreamFactory, controlOrigin, refreshBridgeFromHost } from "./bridge";
import type { RuntimeEvent } from "./schema";

export type EventChannelState = "idle" | "connecting" | "open" | "reconnecting" | "offline";

const HEARTBEAT_TIMEOUT_MS = 45_000;
const RECONNECT_MAX_MS = 15_000;

export type RuntimeEventChannelOptions = {
  /** query `types` 过滤（逗号分隔），如 ["request.completed","health.changed"]。 */
  types?: string[];
  onEvent: (ev: RuntimeEvent) => void;
  onState: (s: EventChannelState) => void;
  /** 传signal以便外部整体终止。 */
  signal?: AbortSignal;
};

export class RuntimeEventChannel {
  private opts: RuntimeEventChannelOptions;
  private abort = new AbortController();
  private stopped = true;
  private lastEventId?: string;
  private attempt = 0;
  private reconnectTimer?: number;
  private watchdogTimer?: number;
  private watchdogTimedOut = false;

  constructor(opts: RuntimeEventChannelOptions) {
    this.opts = opts;
    if (opts.signal) {
      opts.signal.addEventListener("abort", () => this.stop(), { once: true });
    }
  }

  get state(): EventChannelState {
    return this.stopped ? "idle" : this.readState;
  }
  private readState: EventChannelState = "idle";

  private setState(s: EventChannelState) {
    this.readState = s;
    this.opts.onState(s);
  }

  start() {
    if (!this.stopped) return;
    this.stopped = false;
    void this.loop();
  }

  stop() {
    if (this.stopped) return;
    this.stopped = true;
    this.abort.abort();
    if (this.reconnectTimer) window.clearTimeout(this.reconnectTimer);
    if (this.watchdogTimer) window.clearTimeout(this.watchdogTimer);
    this.setState("idle");
  }

  reconnectNow() {
    if (this.stopped) {
      this.start();
      return;
    }
    this.attempt = 0;
    if (this.reconnectTimer) window.clearTimeout(this.reconnectTimer);
    if (this.watchdogTimer) window.clearTimeout(this.watchdogTimer);
    this.abort.abort();
    void this.loop();
  }

  private scheduleReconnect() {
    if (this.stopped) return;
    const base = Math.min(RECONNECT_MAX_MS, 1000 * 2 ** this.attempt);
    const delay = base / 2 + Math.random() * (base / 2);
    this.attempt++;
    this.setState(navigator.onLine ? "reconnecting" : "offline");
    this.reconnectTimer = window.setTimeout(() => void this.loop(), delay);
  }

  private async loop(): Promise<void> {
    if (this.stopped) return;
    this.abort = new AbortController();
    this.watchdogTimedOut = false;
    const signal = this.abort.signal;
    this.setState("connecting");
    await refreshBridgeFromHost();
    if (this.stopped || signal.aborted) return;
    const read = eventStreamFactory();
    const url = `${controlOrigin()}/api/events${this.opts.types?.length ? `?types=${this.opts.types.map(encodeURIComponent).join(",")}` : ""}`;
    try {
      const stream = await read({ url, lastEventId: this.lastEventId, signal });
      this.attempt = 0;
      this.setState("open");
      await this.pump(stream);
      // pump 正常返回 = 服务端关闭流 → 重连。
      this.scheduleReconnect();
    } catch (e) {
      if (this.stopped) return;
      if (signal.aborted && !this.watchdogTimedOut) return;
      if (e instanceof DOMException && e.name === "AbortError") {
        this.scheduleReconnect();
        return;
      }
      this.scheduleReconnect();
    }
  }

  /** 解析 SSE 帧；只处理 `event: runtime`（contract §3.12）。 */
  private async pump(stream: ReadableStream<Uint8Array>): Promise<void> {
    const reader = stream.getReader();
    const decoder = new TextDecoder();
    let buf = "";
    const touch = () => {
      if (this.watchdogTimer) window.clearTimeout(this.watchdogTimer);
      this.watchdogTimer = window.setTimeout(() => {
        // 心跳超时：断流重连（否则半开连接会永远挂着假在线）。
        this.watchdogTimedOut = true;
        this.abort.abort();
      }, HEARTBEAT_TIMEOUT_MS);
    };
    touch();
    try {
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        touch();
        buf += decoder.decode(value, { stream: true });
        let idx: number;
        while ((idx = buf.indexOf("\n\n")) >= 0) {
          const frame = buf.slice(0, idx);
          buf = buf.slice(idx + 2);
          this.dispatchFrame(frame);
        }
      }
    } finally {
      if (this.watchdogTimer) window.clearTimeout(this.watchdogTimer);
      reader.releaseLock();
    }
  }

  private dispatchFrame(frame: string) {
    let eventName = "message";
    let data = "";
    let eventId: string | undefined;
    for (const line of frame.split("\n")) {
      if (line.startsWith("event:")) eventName = line.slice(6).trim();
      else if (line.startsWith("data:")) data += line.slice(5).trimStart();
      else if (line.startsWith("id:")) eventId = line.slice(3).trim();
      else if (line.startsWith(":")) continue; // comment/heartbeat
    }
    if (eventId) this.lastEventId = eventId;
    if (!data || eventName !== "runtime") return; // 心跳帧 data 为空
    let ev: RuntimeEvent;
    try {
      ev = JSON.parse(data) as RuntimeEvent;
    } catch {
      return; // 坏帧丢弃，不中断流
    }
    if (!ev || typeof ev !== "object" || typeof ev.type !== "string") return;
    try {
      this.opts.onEvent(ev);
    } catch {
      /* 订阅方异常不拖垮通道 */
    }
  }
}
