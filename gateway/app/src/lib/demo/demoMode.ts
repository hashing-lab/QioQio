/**
 * 显式 Demo 模式开关与插槽（00-ui-migration-map.md §2.3）。
 *
 * - `DEMO_MODE` 由构建期环境变量 `VITE_DEMO_MODE === "1"` 决定；生产构建下该常量为
 *   `false`，Vite 静态替换 + 死代码消除会删除所有 `if (DEMO_MODE)` 分支，
 *   `demoRuntime`（含 mock.ts/simulator.ts）不会被动态 import，生产 bundle 无模拟器符号。
 * - 本模块绝不 import mock/simulator——它们只出现在 `@/lib/demo/demoRuntime.ts`，
 *   由 App 装配层在 `DEMO_MODE` 为真时动态加载。
 * - Demo 模式仅供 UI 开发与截图：不写任何真实配置、不发起真实网络请求。
 */
import type { Store } from "@/store/useQio";

export const DEMO_MODE: boolean = import.meta.env.VITE_DEMO_MODE === "1";

/**
 * Demo 实现插槽：demoRuntime 启动时注入原型模拟行为，停止时置 null。
 * 生产路径（DEMO_MODE=false）`demoImpl()` 恒为 null，store 一律走 API 分支。
 */
export type DemoImpl = {
  seed: () => void;
  tick: () => void;
  setAgentStrategy: Store["setAgentStrategy"];
  setTakeover: Store["setTakeover"];
  setScenario: Store["setScenario"];
  runChecks: () => void;
  testProvider: Store["testProvider"];
  restoreProxy: Store["restoreProxy"];
  retakeProxy: Store["retakeProxy"];
  resolveConflict: Store["resolveConflict"];
  updateRule: Store["updateRule"];
  moveRule: Store["moveRule"];
  reorderRule: Store["reorderRule"];
  saveRule: Store["saveRule"];
  deleteRule: Store["deleteRule"];
  setDefaultAction: Store["setDefaultAction"];
  updateSettings: Store["updateSettings"];
  updateProvider: Store["updateProvider"];
  addProvider: Store["addProvider"];
  updateModel: Store["updateModel"];
  setHosts: Store["setHosts"];
  addAgent: Store["addAgent"];
  removeAgent: Store["removeAgent"];
  updateAgent: Store["updateAgent"];
  createAgentFromUnknown: Store["createAgentFromUnknown"];
  ignoreUnknown: Store["ignoreUnknown"];
  togglePin: Store["togglePin"];
  setHidden: Store["setHidden"];
  discoverNewAgent: () => void;
  resetDemo: () => void;
};

const implBox: { impl: DemoImpl | null } = { impl: null };

export function setDemoImpl(impl: DemoImpl | null): void {
  implBox.impl = impl;
}

export function demoImpl(): DemoImpl | null {
  return DEMO_MODE ? implBox.impl : null;
}
