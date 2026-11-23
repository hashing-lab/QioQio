import { describe, expect, test } from "bun:test";
import {
  redactHeaderPairs,
  redactQueryString,
  redactSecretValue,
} from "../src/core/redaction";

describe("redaction", () => {
  test("masks authorization bearer and api key headers when enabled", () => {
    const headers = [
      { name: "Authorization", value: "Bearer sk-proj-1234567890wxyz" },
      { name: "x-api-key", value: "sk-ant-abcdef123456" },
      { name: "Content-Type", value: "application/json" },
    ];
    const out = redactHeaderPairs(headers, true);
    expect(out[0]?.value).toBe("Bearer sk-p…wxyz");
    expect(out[1]?.value).toBe("sk-a…3456");
    expect(out[2]?.value).toBe("application/json");
  });

  test("preserves headers when redactEnabled is false", () => {
    const headers = [{ name: "Authorization", value: "Bearer sk-raw-secret" }];
    expect(redactHeaderPairs(headers, false)).toEqual(headers);
  });

  test("masks sensitive query parameters", () => {
    expect(redactQueryString("model=gpt&api_key=sk-secret-998877", true)).toBe(
      "model=gpt&api_key=sk-s…8877",
    );
    expect(redactSecretValue("Bearer sk-a…7890")).toBe("Bearer sk-a…7890");
  });
});
