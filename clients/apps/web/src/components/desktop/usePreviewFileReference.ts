import type { UseComposerResult } from "@qioqio/client-core";
import { useLayoutEffect, useRef, useState } from "react";

export function usePreviewFileReference(
  composer: Pick<UseComposerResult, "text" | "setText" | "addChip">,
  threadId: string,
  canInteract: boolean,
  inspectorExpanded: boolean,
  collapsePreview: () => void,
) {
  const composerInput = useRef<HTMLTextAreaElement>(null);
  const [referenceFocus, setReferenceFocus] = useState<{ threadId: string } | null>(null);
  useLayoutEffect(() => {
    if (!referenceFocus) return;
    if (referenceFocus.threadId !== threadId) {
      setReferenceFocus(null);
      return;
    }
    if (inspectorExpanded) return;
    const input = composerInput.current;
    input?.focus({ preventScroll: true });
    input?.setSelectionRange(input.value.length, input.value.length);
    setReferenceFocus(null);
  }, [referenceFocus, threadId, inspectorExpanded]);

  function referencePreviewFile(relativePath: string) {
    if (!canInteract || !threadId) return;
    const gap = composer.text && !/\s$/.test(composer.text) ? " " : "";
    const next = `${composer.text}${gap}@${relativePath} `;
    composer.setText(next, next.length);
    composer.addChip({ kind: "file", label: relativePath, detail: "" });
    collapsePreview();
    setReferenceFocus({ threadId });
  }

  return {
    composerInput,
    referencePreviewFile: canInteract && threadId ? referencePreviewFile : undefined,
  };
}
