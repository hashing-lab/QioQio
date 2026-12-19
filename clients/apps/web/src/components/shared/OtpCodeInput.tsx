import { type ClipboardEvent, type KeyboardEvent, useRef } from "react";

export interface OtpCodeInputProps {
  value: string;
  disabled?: boolean;
  onChange: (digits: string) => void;
  onComplete?: (digits: string) => void;
  onPasteRaw?: (raw: string) => boolean;
}

const SLOTS = [0, 1, 2, 3, 4, 5] as const;

export function OtpCodeInput({
  value,
  disabled = false,
  onChange,
  onComplete,
  onPasteRaw,
}: OtpCodeInputProps) {
  const refs = useRef<Array<HTMLInputElement | null>>([]);
  const clean = value.replace(/\D/g, "").slice(0, 6);

  const updateAt = (index: number, char: string) => {
    const arr = SLOTS.map((i) => clean[i] ?? "");
    arr[index] = char;
    const next = arr.join("").replace(/\D/g, "").slice(0, 6);
    onChange(next);
    if (char && index < 5) {
      refs.current[index + 1]?.focus();
    }
    if (next.length === 6) {
      onComplete?.(next);
    }
  };

  const handleKeyDown = (index: number, e: KeyboardEvent<HTMLInputElement>) => {
    if (e.key === "Backspace") {
      if (clean[index]) {
        e.preventDefault();
        const arr = SLOTS.map((i) => clean[i] ?? "");
        arr[index] = "";
        onChange(arr.join(""));
      } else if (index > 0) {
        e.preventDefault();
        refs.current[index - 1]?.focus();
        const arr = SLOTS.map((i) => clean[i] ?? "");
        arr[index - 1] = "";
        onChange(arr.join(""));
      }
    } else if (e.key === "ArrowLeft" && index > 0) {
      e.preventDefault();
      refs.current[index - 1]?.focus();
    } else if (e.key === "ArrowRight" && index < 5) {
      e.preventDefault();
      refs.current[index + 1]?.focus();
    }
  };

  const handlePaste = (e: ClipboardEvent<HTMLInputElement>) => {
    const text = e.clipboardData.getData("text").trim();
    if (!text) return;
    e.preventDefault();
    if (onPasteRaw && onPasteRaw(text)) {
      return;
    }
    const digits = text.replace(/\D/g, "").slice(0, 6);
    if (digits.length > 0) {
      onChange(digits);
      refs.current[Math.min(digits.length, 5)]?.focus();
      if (digits.length === 6) {
        onComplete?.(digits);
      }
    }
  };

  return (
    <div className="flex items-center justify-center gap-2" role="group" aria-label="6-digit pairing code">
      {SLOTS.map((idx) => (
        <div key={idx} className="flex items-center gap-2">
          {idx === 3 && (
            <span className="text-[var(--qio-muted)] font-mono text-lg select-none">–</span>
          )}
          <input
            ref={(el) => {
              refs.current[idx] = el;
            }}
            type="text"
            inputMode="numeric"
            autoComplete="one-time-code"
            maxLength={1}
            disabled={disabled}
            aria-label={`Digit ${idx + 1}`}
            value={clean[idx] ?? ""}
            onChange={(e) => {
              const digit = e.target.value.replace(/\D/g, "").slice(-1);
              updateAt(idx, digit);
            }}
            onKeyDown={(e) => handleKeyDown(idx, e)}
            onPaste={handlePaste}
            className="w-11 h-13 sm:w-12 sm:h-14 rounded-[12px] border border-[var(--qio-line)] bg-[var(--qio-raised)] text-center font-mono text-xl font-bold text-[var(--qio-text)] focus:outline-none focus:border-[var(--qio-accent)] focus:ring-2 focus:ring-[var(--qio-accent)]/20 transition-all disabled:opacity-50"
          />
        </div>
      ))}
    </div>
  );
}
