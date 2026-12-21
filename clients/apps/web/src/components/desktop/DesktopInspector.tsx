import type { UseThreadDockResult } from "@qioqio/client-core";
import type { DeviceRole, RemoteThreadSnapshot } from "@qioqio/protocol";
import { ThreadDockPanel } from "../dock/ThreadDockPanel";

export interface DesktopInspectorProps {
  snapshot: RemoteThreadSnapshot | null;
  dock: UseThreadDockResult;
  role: DeviceRole | null;
  onClose: () => void;
  visible?: boolean;
  fileExpanded?: boolean;
  onFileExpandedChange?: (expanded: boolean) => void;
  onReferenceFile?: (relativePath: string) => void;
}

export function DesktopInspector({ snapshot, dock, role, onClose, visible = true, fileExpanded, onFileExpandedChange, onReferenceFile }: DesktopInspectorProps) {
  return (
    <aside
      hidden={!visible}
      className={visible ? `border-l border-[var(--qio-line-subtle)] bg-[var(--qio-surface)] flex flex-col min-h-0 min-w-0 ${fileExpanded ? "flex-1" : "w-[410px] xl:w-[460px] shrink-0"}` : "hidden"}
      onKeyDown={(event) => {
        if (!fileExpanded || event.key !== "Escape" || event.defaultPrevented) return;
        event.preventDefault();
        event.stopPropagation();
        onFileExpandedChange?.(false);
      }}
    >
      <ThreadDockPanel snapshot={snapshot} dock={dock} role={role} onClose={onClose} onEmpty={onClose} visible={visible} fileExpanded={fileExpanded} onFileExpandedChange={onFileExpandedChange} onReferenceFile={onReferenceFile} />
    </aside>
  );
}
