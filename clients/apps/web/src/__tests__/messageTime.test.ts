import { expect, it } from "vitest";
import { messageClock, parseMessageTimestamp } from "../components/shared/messageTime";

it.each(["2026-02-30T09:42:00Z", "2026-09-22T24:00:00Z", "09:42", ""])(
  "does not invent a time or date for %j", (value) => {
    expect(parseMessageTimestamp(value)).toBeUndefined();
    expect(messageClock(value)).toBe(value);
  },
);

it("shows a valid leap-day instant in local time", () => {
  const value = "2024-02-29T23:17:00-04:00";
  const local = new Date(value);
  const pad = (n: number) => String(n).padStart(2, "0");
  expect(messageClock(value)).toBe(`${pad(local.getHours())}:${pad(local.getMinutes())}`);
});
