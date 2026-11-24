import type { DaemonBuildInfo, LegacyHealth, RuntimeStatus } from "@/lib/api/schema";

export type AppBuildInfo = {
  name: string;
  version: string;
  gitSha: string;
  buildId: string;
  buildProfile: string;
  expectedApiRevision: number;
  appHomeDir?: string;
  controlPort?: number;
  hasToken?: boolean;
};

export type DaemonCompatibilityStatus =
  | "unknown"
  | "compatible"
  | "build_skew"
  | "outdated_daemon"
  | "api_revision_mismatch"
  | "contract_mismatch"
  | "auth_rejected";

export type DaemonCompatibilityReport = {
  status: DaemonCompatibilityStatus;
  compatible: boolean;
  headline: string;
  detail: string;
  controlOrigin: string;
};

export function getStaticAppBuildInfo(): AppBuildInfo {
  const version = typeof __APP_VERSION__ !== "undefined" ? __APP_VERSION__ : "0.1.0";
  const gitSha = typeof __APP_GIT_SHA__ !== "undefined" ? __APP_GIT_SHA__ : "unknown";
  const buildId =
    typeof __APP_BUILD_ID__ !== "undefined" ? __APP_BUILD_ID__ : `${version}+${gitSha}`;
  const expectedApiRevision =
    typeof __EXPECTED_API_REVISION__ !== "undefined" ? __EXPECTED_API_REVISION__ : 13;
  return {
    name: "qioqio",
    version,
    gitSha,
    buildId,
    buildProfile: import.meta.env?.DEV ? "debug" : "release",
    expectedApiRevision,
  };
}

export function evaluateDaemonCompatibility(params: {
  app: AppBuildInfo;
  health?: LegacyHealth | null;
  runtime?: RuntimeStatus | null;
  controlOrigin: string;
  authRejected?: boolean;
  contractError?: string | null;
}): DaemonCompatibilityReport {
  const { app, health, runtime, controlOrigin, authRejected, contractError } = params;
  if (contractError) {
    return {
      status: "contract_mismatch",
      compatible: false,
      headline: "Control API 契约版本不匹配",
      detail: contractError,
      controlOrigin,
    };
  }
  const daemonInfo: DaemonBuildInfo | undefined = runtime?.daemon ?? health?.daemon;
  if (!health && !runtime) {
    return {
      status: "unknown",
      compatible: false,
      headline: "尚未检测到运行中的 Daemon",
      detail: `目标地址 ${controlOrigin}`,
      controlOrigin,
    };
  }
  const contractVer = runtime?.contractVersion ?? health?.contractVersion;
  if (contractVer !== undefined && contractVer !== 1) {
    return {
      status: "contract_mismatch",
      compatible: false,
      headline: `Control API 契约版本不兼容 (v${String(contractVer)})`,
      detail: `当前 UI 要求 contractVersion=1，请同步升级 QioQio App 与 Daemon。`,
      controlOrigin,
    };
  }
  if (!daemonInfo) {
    return {
      status: "outdated_daemon",
      compatible: false,
      headline: "检测到旧版 Daemon（缺少构建版本元数据）",
      detail:
        "当前运行的 qioqio-daemon 来自早期版本，尚未提供构建指纹与新 API；请重新构建并运行 ./packaging/install-daemon.sh --apply --upgrade。",
      controlOrigin,
    };
  }
  if (daemonInfo.apiRevision !== app.expectedApiRevision) {
    const behind = daemonInfo.apiRevision < app.expectedApiRevision;
    return {
      status: "api_revision_mismatch",
      compatible: false,
      headline: behind
        ? `Daemon API 代次过旧 (rev ${daemonInfo.apiRevision} < ${app.expectedApiRevision})`
        : `Daemon API 代次高于当前 App (rev ${daemonInfo.apiRevision} > ${app.expectedApiRevision})`,
      detail: behind
        ? "当前运行的 Daemon 早于当前 UI 构建，部分能力可能不可用；请升级并重启 Daemon。"
        : "当前 App 版本早于运行中的 Daemon，请构建或更新最新 QioQio App。",
      controlOrigin,
    };
  }
  if (authRejected) {
    return {
      status: "auth_rejected",
      compatible: false,
      headline: "Control API 鉴权被拒绝 (401)",
      detail:
        "Daemon 健康接口可达，但当前 WebView 持有的 Bearer Token 无效或与运行目录不匹配（常见于 QIOQIO_HOME 混用或 Daemon 重启后未刷新桥接）。",
      controlOrigin,
    };
  }
  if (
    daemonInfo.gitSha &&
    app.gitSha &&
    daemonInfo.gitSha !== "unknown" &&
    app.gitSha !== "unknown" &&
    daemonInfo.gitSha !== app.gitSha
  ) {
    return {
      status: "build_skew",
      compatible: true,
      headline: `App 与 Daemon Git 提交不一致 (${app.gitSha} ≠ ${daemonInfo.gitSha})`,
      detail: `API 代次兼容 (rev ${daemonInfo.apiRevision})，但二进制构建提交不同，建议重新安装并重启以保持完全一致。`,
      controlOrigin,
    };
  }
  return {
    status: "compatible",
    compatible: true,
    headline: `版本一致 (${daemonInfo.buildId})`,
    detail: `API rev ${daemonInfo.apiRevision} · ${controlOrigin}`,
    controlOrigin,
  };
}
