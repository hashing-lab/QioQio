import type { UseSchedulesAndSettingsResult } from "@qioqio/client-core";
import type { DeviceRole } from "@qioqio/protocol";
import {
  Bot,
  Check,
  CheckCircle2,
  Cpu,
  KeyRound,
  Lock,
  Puzzle,
  ShieldAlert,
  Smartphone,
  Sparkles,
  Trash2,
  X,
} from "lucide-react";
import { useUiPrefs } from "../../hooks/useThemeAndLocale";

export function ModelsSettingsSection({ state }: { state: UseSchedulesAndSettingsResult }) {
  const { t } = useUiPrefs();
  const providers = state.overview?.providers ?? [];

  return (
    <div className="space-y-4">
      <div className="rounded-[12px] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3.5 py-2.5 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] flex items-center gap-2">
        <Lock className="w-4 h-4 text-[var(--qio-accent)] shrink-0" />
        <span>
          {t(
            "For security, API keys and provider credentials are read-only over remote Web and can only be edited on the local QioQio Desktop host.",
            "出于安全边界，API 密钥与模型凭据在远程 Web 端仅支持只读查看，须在宿主机 QioQio Desktop 本地修改。"
          )}
        </span>
      </div>

      {providers.length === 0 ? (
        <div className="py-10 text-center text-[var(--qio-font-xs)] text-[var(--qio-muted)]">
          {t("No providers reported by host.", "宿主机暂无已配置模型提供商。")}
        </div>
      ) : (
        <div className="space-y-2">
          {providers.map((p) => (
            <div
              key={p.id}
              className="rounded-[12px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] p-3.5 flex items-center justify-between gap-3"
            >
              <div className="min-w-0 space-y-0.5">
                <div className="flex items-center gap-2">
                  <Cpu className="w-4 h-4 text-[var(--qio-accent)] shrink-0" />
                  <span className="font-semibold text-[var(--qio-font-sm)] text-[var(--qio-text)] truncate">
                    {p.name}
                  </span>
                  <span className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] font-mono text-[10.5px] text-[var(--qio-secondary)]">
                    {p.protocol}
                  </span>
                </div>
                {p.base_url && (
                  <div className="font-mono text-[11px] text-[var(--qio-muted)] truncate">
                    {p.base_url}
                  </div>
                )}
              </div>
              <div className="flex items-center gap-2 shrink-0 text-[11px] font-mono">
                <span className="text-[var(--qio-secondary)]">
                  {p.model_count ?? 0} {t("models", "个模型")}
                </span>
                {p.key_stored && (
                  <span
                    title={t("Key stored locally", "本地已存储密钥")}
                    className="inline-flex items-center gap-1 px-1.5 py-0.5 rounded bg-[var(--qio-success-soft)] text-[var(--qio-success)]"
                  >
                    <KeyRound className="w-3 h-3" />
                    <span>{t("Key OK", "已配密钥")}</span>
                  </span>
                )}
              </div>
            </div>
          ))}
        </div>
      )}
    </div>
  );
}

export function ExtensionsSettingsSection({ state }: { state: UseSchedulesAndSettingsResult }) {
  const { t } = useUiPrefs();
  const agents = state.overview?.agents ?? [];
  const skills = state.overview?.skills ?? [];

  return (
    <div className="space-y-5">
      <section className="space-y-2">
        <h3 className="text-[var(--qio-font-xs)] font-semibold text-[var(--qio-secondary)] flex items-center gap-1.5">
          <Bot className="w-3.5 h-3.5" />
          <span>{t("Local Agent Runtimes (ACP)", "本地代理运行时 (ACP)")}</span>
        </h3>
        <div className="grid grid-cols-1 sm:grid-cols-2 gap-2">
          {agents.map((a) => (
            <div
              key={a.id}
              className="rounded-[12px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-3 py-2.5 flex items-center justify-between gap-2 text-[var(--qio-font-xs)]"
            >
              <span className="font-medium text-[var(--qio-text)]">{a.label}</span>
              <span
                className={`px-1.5 py-0.5 rounded font-mono text-[10.5px] ${
                  a.available
                    ? "bg-[var(--qio-success-soft)] text-[var(--qio-success)]"
                    : "bg-[var(--qio-sunken)] text-[var(--qio-muted)]"
                }`}
              >
                {a.available ? t("Ready", "可用") : t("Not installed", "未安装")}
              </span>
            </div>
          ))}
        </div>
      </section>

      <section className="space-y-2">
        <h3 className="text-[var(--qio-font-xs)] font-semibold text-[var(--qio-secondary)] flex items-center gap-1.5">
          <Sparkles className="w-3.5 h-3.5" />
          <span>
            {t("Discovered Skills", "已发现技能")} ({skills.length})
          </span>
        </h3>
        {skills.length === 0 ? (
          <div className="text-[var(--qio-font-xs)] text-[var(--qio-muted)] py-4">
            {t("No SKILL.md files discovered.", "暂未发现本地技能。")}
          </div>
        ) : (
          <div className="space-y-1.5">
            {skills.map((sk) => (
              <div
                key={`${sk.source}:${sk.name}`}
                className="rounded-[12px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-3 py-2 text-[var(--qio-font-xs)] space-y-0.5"
              >
                <div className="flex items-center justify-between gap-2">
                  <span className="font-mono font-semibold text-[var(--qio-text)]">{sk.name}</span>
                  <span className="text-[10.5px] font-mono text-[var(--qio-muted)]">{sk.source}</span>
                </div>
                {sk.description && (
                  <div className="text-[var(--qio-secondary)]">{sk.description}</div>
                )}
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}

export function ModulesSettingsSection({
  state,
  isAdmin,
}: {
  state: UseSchedulesAndSettingsResult;
  isAdmin: boolean;
}) {
  const { t } = useUiPrefs();
  const modules = state.overview?.modules ?? [];

  return (
    <div className="space-y-3">
      {!isAdmin && (
        <div className="rounded-[12px] border border-[var(--qio-line)] bg-[var(--qio-raised)] px-3 py-2 text-[var(--qio-font-xs)] text-[var(--qio-secondary)] flex items-center gap-2">
          <ShieldAlert className="w-4 h-4 text-[var(--qio-warning)] shrink-0" />
          <span>
            {t("Toggling M01–M13 host modules requires Admin role.", "切换宿主机模块开关仅限管理员。")}
          </span>
        </div>
      )}
      <div className="space-y-2">
        {modules.map((m) => (
          <div
            key={m.id}
            className="rounded-[12px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] p-3 flex items-center justify-between gap-3"
          >
            <div className="min-w-0 space-y-0.5">
              <div className="flex items-center gap-2 text-[var(--qio-font-xs)] font-semibold text-[var(--qio-text)]">
                <Puzzle className="w-3.5 h-3.5 text-[var(--qio-accent)] shrink-0" />
                <span className="truncate">{m.label}</span>
              </div>
              {m.description && (
                <div className="text-[11.5px] text-[var(--qio-secondary)]">{m.description}</div>
              )}
            </div>
            <button
              type="button"
              disabled={!isAdmin}
              onClick={() => void state.toggleModule(m.id, { scope: "global" })}
              className={`h-7 px-3 rounded-full text-[11px] font-medium shrink-0 transition-colors cursor-pointer disabled:opacity-45 ${
                m.enabled
                  ? "bg-[var(--qio-accent)] text-[var(--qio-on-accent)]"
                  : "border border-[var(--qio-line)] bg-[var(--qio-raised)] text-[var(--qio-muted)]"
              }`}
            >
              {m.enabled ? t("On", "开启") : t("Off", "关闭")}
            </button>
          </div>
        ))}
      </div>
    </div>
  );
}

export function SystemDevicesSection({
  state,
  isAdmin,
  currentDeviceId,
}: {
  state: UseSchedulesAndSettingsResult;
  isAdmin: boolean;
  currentDeviceId: string | null;
}) {
  const { t } = useUiPrefs();
  const pending = state.overview?.pending_pairings ?? [];
  const devices = state.overview?.paired_devices ?? [];
  const checks = state.overview?.env_checks ?? [];

  return (
    <div className="space-y-5 text-[var(--qio-font-xs)]">
      {pending.length > 0 && (
        <section className="space-y-2">
          <h3 className="font-semibold text-[var(--qio-warning)]">
            {t("Pending Requests", "待确认的连接请求")} ({pending.length})
          </h3>
          {pending.map((p) => (
            <div
              key={p.pair_id}
              className="rounded-[12px] border border-[var(--qio-warning)]/50 bg-[var(--qio-warning-soft)]/40 p-3 flex items-center justify-between gap-2 flex-wrap"
            >
              <div>
                <div className="font-semibold text-[var(--qio-text)]">
                  {p.device_name || t("New device", "新设备")} ·{" "}
                  <span className="font-mono">{p.confirm_code}</span>
                </div>
              </div>
              {isAdmin && (
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    onClick={() =>
                      void state.managePairedDevice("approve_pairing", p.pair_id, "admin" as DeviceRole)
                    }
                    className="h-7 px-2.5 rounded-[var(--qio-radius-md)] bg-[var(--qio-accent)] text-[var(--qio-on-accent)] inline-flex items-center gap-1 cursor-pointer"
                  >
                    <Check className="w-3.5 h-3.5" />
                    <span>{t("Allow", "允许")}</span>
                  </button>
                  <button
                    type="button"
                    onClick={() => void state.managePairedDevice("reject_pairing", p.pair_id)}
                    className="h-7 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-danger)]/50 text-[var(--qio-danger)] inline-flex items-center gap-1 cursor-pointer"
                  >
                    <X className="w-3.5 h-3.5" />
                    <span>{t("Reject", "拒绝")}</span>
                  </button>
                </div>
              )}
            </div>
          ))}
        </section>
      )}

      <section className="space-y-2">
        <h3 className="font-semibold text-[var(--qio-secondary)] flex items-center gap-1.5">
          <Smartphone className="w-3.5 h-3.5" />
          <span>
            {t("Connected Devices", "已连接设备")} ({devices.length})
          </span>
        </h3>
        <div className="space-y-1.5">
          {devices.map((d) => {
            const isSelf = d.device_id === currentDeviceId;
            return (
              <div
                key={d.device_id}
                className="rounded-[12px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-3 py-2.5 flex items-center justify-between gap-2"
              >
                <div className="min-w-0">
                  <div className="font-medium text-[var(--qio-text)] flex items-center gap-1.5">
                    <span className="truncate">{d.name}</span>
                    {isSelf && (
                      <span className="px-1.5 py-0.5 rounded bg-[var(--qio-accent-soft)] text-[var(--qio-accent)] text-[10px]">
                        {t("This device", "当前设备")}
                      </span>
                    )}
                    {d.revoked && (
                      <span className="px-1.5 py-0.5 rounded bg-[var(--qio-danger-soft)] text-[var(--qio-danger)] text-[10px]">
                        {t("Removed", "已移除")}
                      </span>
                    )}
                  </div>
                </div>
                {isAdmin && !d.revoked && !isSelf && (
                  <button
                    type="button"
                    onClick={() => void state.managePairedDevice("revoke_device", d.device_id)}
                    className="h-7 px-2.5 rounded-[var(--qio-radius-md)] border border-[var(--qio-danger)]/45 text-[var(--qio-danger)] hover:bg-[var(--qio-danger-soft)] inline-flex items-center gap-1 cursor-pointer shrink-0"
                  >
                    <Trash2 className="w-3 h-3" />
                    <span>{t("Remove", "移除")}</span>
                  </button>
                )}
              </div>
            );
          })}
        </div>
      </section>

      <section className="space-y-2">
        <h3 className="font-semibold text-[var(--qio-secondary)] flex items-center gap-1.5">
          <CheckCircle2 className="w-3.5 h-3.5" />
          <span>
            {t("Environment Check", "电脑环境检查")} ({checks.length})
          </span>
        </h3>
        {checks.length === 0 ? (
          <div className="text-[var(--qio-muted)] py-3">
            {t("No environment check report cached yet.", "宿主机尚未生成环境检查报告。")}
          </div>
        ) : (
          <div className="space-y-1.5">
            {checks.map((c) => (
              <div
                key={c.id}
                className="rounded-[10px] border border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] px-3 py-2 flex items-start justify-between gap-2"
              >
                <div className="min-w-0">
                  <div className="font-medium text-[var(--qio-text)]">{c.title}</div>
                  {c.detail && (
                    <div className="text-[11px] font-mono text-[var(--qio-muted)] break-all">
                      {c.detail}
                    </div>
                  )}
                </div>
                <span className="px-1.5 py-0.5 rounded bg-[var(--qio-sunken)] font-mono text-[10px] text-[var(--qio-secondary)] shrink-0">
                  {c.severity}
                </span>
              </div>
            ))}
          </div>
        )}
      </section>
    </div>
  );
}
