import { render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { TimelineItemView } from "../components/shared/TimelineItemView";

it("uses the secondary text size for the user message timestamp and actions", () => {
  render(<TimelineItemView item={{kind: "user_message", id: "sample", text: "Example", timestamp: "13:06", chips: []}}
    role="viewer" isMobile={false} onResolveApproval={vi.fn()} onAnswerQuestion={vi.fn()} onResolvePlan={vi.fn()} />);
  const time = screen.getByTitle("13:06");
  expect(time.parentElement).toHaveClass("text-[length:var(--qio-font-xs)]");
  expect(time.parentElement).toContainElement(screen.getByRole("button", {name: "Copy message"}));
});
