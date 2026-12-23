const RFC3339 = /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})$/i;

export function parseMessageTimestamp(value: string): Date | undefined {
  if (!RFC3339.test(value)) return;
  // Date.parse normalizes impossible calendar days instead of rejecting them.
  // Check the written date before applying its timezone offset.
  const date = value.slice(0, 10);
  const calendarDay = new Date(date + "T00:00:00Z");
  if (!Number.isFinite(calendarDay.getTime()) || calendarDay.toISOString().slice(0, 10) !== date) return;
  const ms = Date.parse(value);
  return Number.isFinite(ms) ? new Date(ms) : undefined;
}

export function messageClock(timestamp: string) {
  const time = parseMessageTimestamp(timestamp);
  if (!time) return timestamp;
  return `${String(time.getHours()).padStart(2, "0")}:${String(time.getMinutes()).padStart(2, "0")}`;
}
