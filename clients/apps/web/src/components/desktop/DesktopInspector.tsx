import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole, RemoteThreadSnapshot } from "@qioqio/protocol";
import { ThreadDockPanel } from "../dock/ThreadDockPanel";

export interface DesktopInspectorProps {
  snapshot: RemoteThreadSnapshot | null;
  dock: UseThreadDockResult;
  role: DeviceRole | null;
  onClose: () => void;
}

export function DesktopInspector({ snapshot, dock, role, onClose }: DesktopInspectorProps) {
  return (
    <aside className="w-[410px] xl:w-[460px] shrink-0 border-l border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] flex flex-col min-h-0">
      <ThreadDockPanel snapshot={snapshot} dock={dock} role={role} onClose={onClose} />
    </aside>
  );
}
