import type { ComponentProps } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { FilesDockTab } from "../components/dock/FilesDockTab";

vi.mock("../hooks/useThemeAndLocale", () => ({ useUiPrefs: () => ({ t: (en: string) => en }) }));

it("distinguishes file types without changing file and folder actions", () => {
  const examples = [
    ["example.RS", "file-code"], ["CARGO.TOML", "file-json"], ["package-lock.json", "file-lock"],
    [".env.local", "file-lock"], ["photo.WEBP", "file-image"], ["info.csv", "file-spreadsheet"],
    ["README.md", "file-text"], ["Makefile", "file-terminal"], ["copy.tar.gz", "file-archive"],
    [".unknown", "file"], ["archive.zip", "folder"],
  ];
  const readFile = vi.fn(), listFiles = vi.fn();
  const dock = { currentDir: "", openFile: null, readFile, listFiles,
    files: examples.map(([name, icon]) => ({name, rel_path: name, is_dir: icon === "folder"})),
  } as unknown as ComponentProps<typeof FilesDockTab>["dock"];
  render(<FilesDockTab dock={dock} />);
  for (const [name, icon] of examples) {
    const row = screen.getByRole("button", {name});
    expect(row.querySelector("svg")?.classList.contains(`lucide-${icon}`)).toBe(true);
    fireEvent.click(row);
    expect(icon === "folder" ? listFiles : readFile).toHaveBeenCalledWith(name);
  }
});
