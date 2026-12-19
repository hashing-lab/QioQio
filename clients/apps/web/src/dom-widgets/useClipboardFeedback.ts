import { useEffect, useRef, useState } from "react";

export function useClipboardFeedback() {
  const [feedback, setFeedback] = useState<{ key: string; result: "copied" | "failed" }>();
  const attempt = useRef(0);

  useEffect(() => {
    if (feedback?.result !== "copied") return;
    const timer = setTimeout(() => setFeedback(undefined), 1500);
    return () => clearTimeout(timer);
  }, [feedback]);

  async function copy(key: string, text: string) {
    const current = ++attempt.current;
    setFeedback(undefined);
    const clipboard = navigator.clipboard;
    if (typeof clipboard?.writeText !== "function") {
      setFeedback({ key, result: "failed" });
      return;
    }
    try {
      await clipboard.writeText(text);
      if (current === attempt.current) setFeedback({ key, result: "copied" });
    } catch {
      if (current === attempt.current) setFeedback({ key, result: "failed" });
    }
  }

  return { feedback, copy };
}
