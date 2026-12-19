import { act, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  HIGH_RISK_HOLD_DURATION_MS,
  type HighRiskApprovalItem,
  MobileHighRiskApprovalBar,
} from "../components/mobile/MobileHighRiskApprovalBar";

const SAMPLE_CARD: HighRiskApprovalItem = {
  kind: "approval_card",
  id: "card-hr-1",
  high_risk: true,
  tool_name: "bash",
  target: "rm -rf build/",
  preview: "rm -rf build/",
  reason: "Destructive filesystem operation",
  supports_session: false,
  resolution: null,
};

describe("MobileHighRiskApprovalBar", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("requires 1.2s continuous hold for Admin role and cancels if released early", () => {
    const onResolve = vi.fn();
    render(
      <MobileHighRiskApprovalBar card={SAMPLE_CARD} role="admin" onResolve={onResolve} />
    );

    const holdBtn = screen.getByTestId("high-risk-hold-button");
    expect(holdBtn).not.toBeDisabled();

    // Release early at 600ms -> must not approve
    fireEvent.pointerDown(holdBtn);
    act(() => {
      vi.advanceTimersByTime(600);
    });
    fireEvent.pointerUp(holdBtn);
    expect(onResolve).not.toHaveBeenCalled();

    // Hold full 1200ms -> must approve allow_once
    fireEvent.pointerDown(holdBtn);
    act(() => {
      vi.advanceTimersByTime(HIGH_RISK_HOLD_DURATION_MS + 60);
    });
    expect(onResolve).toHaveBeenCalledTimes(1);
    expect(onResolve).toHaveBeenCalledWith("card-hr-1", "allow_once");
  });

  it("disables high-risk approval with explicit role hint for operator and viewer", () => {
    const onResolve = vi.fn();
    const { rerender } = render(
      <MobileHighRiskApprovalBar card={SAMPLE_CARD} role="operator" onResolve={onResolve} />
    );

    const holdBtn = screen.getByTestId("high-risk-hold-button");
    expect(holdBtn).toBeDisabled();
    expect(screen.getByTestId("high-risk-role-disabled-hint")).toHaveTextContent(
      /Admin role required.*operator/i
    );

    fireEvent.pointerDown(holdBtn);
    act(() => {
      vi.advanceTimersByTime(HIGH_RISK_HOLD_DURATION_MS + 100);
    });
    expect(onResolve).not.toHaveBeenCalled();

    // Deny button still works for operator
    fireEvent.click(screen.getByRole("button", { name: /Deny/i }));
    expect(onResolve).toHaveBeenCalledWith("card-hr-1", "deny");

    rerender(
      <MobileHighRiskApprovalBar card={SAMPLE_CARD} role="viewer" onResolve={onResolve} />
    );
    expect(screen.getByTestId("high-risk-hold-button")).toBeDisabled();
    expect(screen.getByTestId("high-risk-role-disabled-hint")).toHaveTextContent(
      /Admin role required.*viewer/i
    );
  });
});
