import { Minus, Plus, X } from "lucide-react";
import { useQio } from "@/store/useQio";

export function TrafficLights() {
  const s = useQio();
  const close = () =>
    s.settings.closeBehavior === "quit" ? s.setWindow("quit") : s.setWindow("closed");
  const btn =
    "flex size-3 items-center justify-center rounded-full shadow-[inset_0_0_0_0.5px_rgba(0,0,0,0.18)] [&_svg]:size-2 [&_svg]:opacity-0 group-hover/tl:[&_svg]:opacity-70";
  return (
    <div className="group/tl flex items-center gap-2" role="group" aria-label="窗口控制">
      <button
        aria-label={s.settings.closeBehavior === "quit" ? "关闭并退出" : "关闭窗口（后台继续运行）"}
        onClick={close}
        className={`${btn} bg-[#ff5f57]`}
      >
        <X strokeWidth={3} className="text-[#4d0000]" />
      </button>
      <button
        aria-label="最小化"
        onClick={() => s.setWindow("closed")}
        className={`${btn} bg-[#febc2e]`}
      >
        <Minus strokeWidth={3} className="text-[#5a3c00]" />
      </button>
      <button
        aria-label={s.maximized ? "还原窗口" : "缩放窗口"}
        onClick={() => s.setMaximized(!s.maximized)}
        className={`${btn} bg-[#28c840]`}
      >
        <Plus strokeWidth={3} className="text-[#003a00]" />
      </button>
    </div>
  );
}
