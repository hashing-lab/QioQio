import * as React from "react";
import { logAppError, redactDiagnosticText } from "@/lib/diagnostics/appLogger";

const STORAGE_KEY = "qioqio-ui-v2";

type Props = {
  scope: string;
  children: React.ReactNode;
  onRecoverHome?: () => void;
};

type State = {
  error: Error | null;
  componentStack: string | null;
};

function resetPersistedPageToHome(): void {
  try {
    const raw = window.localStorage.getItem(STORAGE_KEY);
    if (raw) {
      const parsed = JSON.parse(raw) as { state?: Record<string, unknown>; version?: number };
      if (parsed && typeof parsed === "object" && parsed.state) {
        parsed.state.page = "home";
        window.localStorage.setItem(STORAGE_KEY, JSON.stringify(parsed));
      }
    }
  } catch {
    /* ignore storage errors */
  }
  try {
    window.location.hash = "#home";
  } catch {
    /* ignore */
  }
}

/** 防止未捕获 React 渲染异常直接导致整个窗口白屏，并把崩溃上下文写入宿主机运行日志。 */
export class AppErrorBoundary extends React.Component<Props, State> {
  state: State = { error: null, componentStack: null };

  static getDerivedStateFromError(error: Error): Partial<State> {
    return { error };
  }

  componentDidCatch(error: Error, info: React.ErrorInfo): void {
    const componentStack = info.componentStack ?? null;
    this.setState({ componentStack });
    logAppError("react.error_boundary", error, {
      scope: this.props.scope,
      hash: typeof window !== "undefined" ? window.location.hash : "",
      componentStack: componentStack ?? "",
    });
  }

  private handleReturnHome = (): void => {
    resetPersistedPageToHome();
    this.props.onRecoverHome?.();
    this.setState({ error: null, componentStack: null });
  };

  private handleReload = (): void => {
    window.location.reload();
  };

  render() {
    const { error, componentStack } = this.state;
    if (!error) return this.props.children;

    const safeMsg = redactDiagnosticText(error.message || String(error));
    const safeStack = redactDiagnosticText(
      [error.stack, componentStack].filter(Boolean).join("\n").trim(),
    );

    return (
      <div
        role="alert"
        style={{
          minHeight: "100%",
          width: "100%",
          display: "flex",
          alignItems: "center",
          justifyContent: "center",
          padding: "24px",
          backgroundColor: "var(--bg-surface, #f8fafc)",
          color: "var(--text-fg, #0f172a)",
          fontFamily: "-apple-system, BlinkMacSystemFont, sans-serif",
        }}
      >
        <div
          style={{
            maxWidth: "600px",
            width: "100%",
            borderRadius: "12px",
            border: "1px solid rgba(220, 38, 38, 0.25)",
            backgroundColor: "var(--bg-raised, #ffffff)",
            padding: "20px",
            boxShadow: "0 8px 28px rgba(0,0,0,0.08)",
          }}
        >
          <div style={{ fontSize: "15px", fontWeight: 600, color: "#dc2626" }}>
            界面渲染异常（已记录运行日志）
          </div>
          <p style={{ marginTop: "8px", fontSize: "12.5px", lineHeight: 1.5, opacity: 0.85 }}>
            作用域：<code style={{ fontFamily: "ui-monospace, monospace" }}>{this.props.scope}</code>
            {" · "}
            错误：<code style={{ fontFamily: "ui-monospace, monospace" }}>{safeMsg}</code>
          </p>
          <p style={{ marginTop: "6px", fontSize: "11.5px", opacity: 0.7 }}>
            本地运行日志：<code style={{ fontFamily: "ui-monospace, monospace" }}>~/Library/Logs/com.qioqio.desktop/qioqio-app.log</code>
          </p>
          {safeStack && (
            <details style={{ marginTop: "10px", fontSize: "11px" }}>
              <summary style={{ cursor: "pointer", opacity: 0.8 }}>查看异常堆栈详情</summary>
              <pre
                style={{
                  marginTop: "6px",
                  maxHeight: "180px",
                  overflow: "auto",
                  padding: "10px",
                  borderRadius: "8px",
                  backgroundColor: "rgba(15, 23, 42, 0.06)",
                  fontFamily: "ui-monospace, Menlo, monospace",
                  fontSize: "10.5px",
                  whiteSpace: "pre-wrap",
                  wordBreak: "break-word",
                }}
              >
                {safeStack}
              </pre>
            </details>
          )}
          <div style={{ marginTop: "16px", display: "flex", gap: "8px", flexWrap: "wrap" }}>
            <button
              type="button"
              onClick={this.handleReturnHome}
              style={{
                cursor: "pointer",
                borderRadius: "8px",
                border: "none",
                backgroundColor: "#2563eb",
                color: "#ffffff",
                padding: "7px 14px",
                fontSize: "12px",
                fontWeight: 500,
              }}
            >
              返回总览页
            </button>
            <button
              type="button"
              onClick={this.handleReload}
              style={{
                cursor: "pointer",
                borderRadius: "8px",
                border: "1px solid rgba(100,116,139,0.35)",
                backgroundColor: "transparent",
                color: "inherit",
                padding: "7px 14px",
                fontSize: "12px",
                fontWeight: 500,
              }}
            >
              重新加载界面
            </button>
          </div>
        </div>
      </div>
    );
  }
}
