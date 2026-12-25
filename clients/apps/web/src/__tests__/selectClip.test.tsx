import { fireEvent, render, screen } from "@testing-library/react";
import { expect, test, vi } from "vitest";
import { FloatingSelect } from "../components/ui/FloatingMenu";

test("a dropdown refits its clipping ancestor on resize and scroll", () => {
  const change = vi.fn();
  const root = document.documentElement;
  const saved = Object.getOwnPropertyDescriptor(root, "clientWidth");
  let viewport = 680;
  Object.defineProperty(root, "clientWidth", { configurable: true, get: () => viewport });
  try {
    const { container } = render(
      <section style={{ overflowX: "auto" }}>
        <FloatingSelect align="end" ariaLabel="Project" value="a" options={[
          { value: "a", label: "A" }, { value: "b", label: "Long project".repeat(24) },
        ]} onChange={change} />
      </section>,
    );
    const clip = container.querySelector("section")!;
    let left = 17;
    Object.defineProperty(clip, "clientWidth", { get: () => viewport - 34 });
    vi.spyOn(clip, "getBoundingClientRect").mockImplementation(
      () => ({ left } as DOMRect),
    );
    fireEvent.click(screen.getByRole("button", { name: "Project" }));
    const menu = screen.getByRole("menu");
    expect(menu.style.maxWidth).toBe("646px");
    expect(menu.style.minWidth).toBe("216px");
    viewport = 320;
    fireEvent.resize(window);
    expect(menu.style.maxWidth).toBe("286px");
    viewport = 680;
    fireEvent.resize(window);
    expect(menu.style.maxWidth).toBe("646px");
    left = -20;
    fireEvent.scroll(clip);
    expect(menu.style.maxWidth).toBe("618px");
    fireEvent.click(screen.getAllByRole("menuitem")[1]);
    expect(change).toHaveBeenCalledWith("b");
    expect(screen.queryByRole("menu")).toBeNull();
  } finally {
    if (saved) Object.defineProperty(root, "clientWidth", saved);
    else Reflect.deleteProperty(root, "clientWidth");
    vi.restoreAllMocks();
  }
});
