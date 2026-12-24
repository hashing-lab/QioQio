import { render, screen, within, fireEvent } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import type { ComponentProps } from "react";
import { MobileSessionsDrawer } from "../components/mobile/MobileSessionsDrawers";
vi.mock("../hooks/useThemeAndLocale",()=>({useUiPrefs:()=>({t:(en:string)=>en})}));
const originalMethods = Object.getOwnPropertyDescriptors(HTMLDialogElement.prototype);
afterEach(() => {
  for (const name of ["showModal", "close"] as const) {
    const descriptor = originalMethods[name];
    if (descriptor) Object.defineProperty(HTMLDialogElement.prototype, name, descriptor);
    else Reflect.deleteProperty(HTMLDialogElement.prototype, name);
  }
});
it("requires explicit confirmation before mobile conversation deletion",()=>{
 HTMLDialogElement.prototype.showModal = function(){ this.setAttribute("open",""); };
 HTMLDialogElement.prototype.close = function(){ this.removeAttribute("open"); };
 const del=vi.fn(), close=vi.fn();
 const draw=(active:string, include=true, canInteract=true, open=true)=><MobileSessionsDrawer open={open} onOpenChange={close} activeThreadId={active} canInteract={canInteract} onOpenNewThread={()=>{}} workspace={{threads:[...(include?[{id:"A",title:"Alpha"}]:[]),{id:"B",title:"Beta"}],deleteThread:del} as unknown as ComponentProps<typeof MobileSessionsDrawer>["workspace"]}/>;
 const r=render(draw("B")); const button=screen.getAllByRole("button",{name:"Delete"})[0];
 fireEvent.click(button); expect(del).not.toHaveBeenCalled();
 const dialog=screen.getByRole("alertdialog"); expect(within(dialog).getByText("Alpha")).toBeVisible();
 expect(within(dialog).getByRole("button",{name:"Cancel"})).toHaveFocus();
 fireEvent.keyDown(document.activeElement!,{key:"Escape"}); expect(button).toHaveFocus();
 fireEvent.click(button); fireEvent.click(screen.getByRole("button",{name:"Cancel"})); expect(del).not.toHaveBeenCalled();
 fireEvent.click(button); r.rerender(draw("A")); expect(screen.queryByRole("alertdialog")).toBeNull();
 fireEvent.click(button); r.rerender(draw("A",false)); expect(screen.queryByRole("alertdialog")).toBeNull();
 r.rerender(draw("A")); expect(screen.queryByRole("alertdialog")).toBeNull();
 fireEvent.click(screen.getAllByRole("button",{name:"Delete"})[0]); r.rerender(draw("A",true,false));
 r.rerender(draw("A")); expect(screen.queryByRole("alertdialog")).toBeNull();
 fireEvent.click(screen.getAllByRole("button",{name:"Delete"})[0]); r.rerender(draw("A",true,true,false));
 r.rerender(draw("A")); expect(screen.queryByRole("alertdialog")).toBeNull(); expect(del).not.toHaveBeenCalled();
 fireEvent.click(screen.getAllByRole("button",{name:"Delete"})[0]); const confirm=within(screen.getByRole("alertdialog")).getByRole("button",{name:"Delete"});
 fireEvent.click(confirm); fireEvent.click(confirm); expect(del.mock.calls).toEqual([["A"]]);
});
