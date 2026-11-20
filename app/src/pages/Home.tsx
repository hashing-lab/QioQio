import { useQio } from "@/store/useQio";
import { AgentDock } from "@/components/agents/AgentDock";
import { AgentInspector } from "@/components/agents/AgentInspector";
import { RecentRequests } from "@/components/requests/RecentRequests";
import { Drawer } from "@/components/ui/dialog";
import { useLayout } from "@/components/shell/layout";

export function Home() {
  const s = useQio();
  const { inspector } = useLayout();
  return (
    <div className="flex h-full min-h-0">
      <div className="thin-scroll flex min-w-0 flex-1 flex-col gap-6 overflow-y-auto px-5 pt-4 pb-6">
        <AgentDock />
        <RecentRequests />
      </div>
      {inspector === "fixed" ? (
        <aside className="w-[340px] shrink-0 border-l border-line bg-black/[0.012] dark:bg-white/[0.012]">
          <AgentInspector />
        </aside>
      ) : (
        <Drawer
          open={s.inspectorOpen}
          onOpenChange={s.setInspectorOpen}
          label="Agent 策略"
          width={360}
          modal={false}
        >
          <AgentInspector onClose={() => s.setInspectorOpen(false)} />
        </Drawer>
      )}
    </div>
  );
}
