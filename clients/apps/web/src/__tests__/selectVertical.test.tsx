import {fireEvent,render,screen} from "@testing-library/react";
import {expect,test,vi} from "vitest";
import {FloatingSelect} from "../components/ui/FloatingMenu";

test("opt-in bottom select flips above a low anchor and refits on scroll and resize",()=>{
  let anchor=150;
  const rect=(top:number,bottom:number)=>({top,bottom,left:0,right:300} as DOMRect);
  const height=vi.spyOn(Element.prototype,"clientHeight","get").mockReturnValue(200);
  const content=vi.spyOn(Element.prototype,"scrollHeight","get").mockReturnValue(600);
  const bounds=vi.spyOn(Element.prototype,"getBoundingClientRect").mockImplementation(function(this:Element){
    return this.matches(".relative")?rect(anchor,anchor+24):rect(0,200);
  });
  try{
    render(<section style={{overflowY:"auto"}}><FloatingSelect ariaLabel="Project" value="a" options={[{value:"a",label:"A"}]} placement="bottom" fitVertical onChange={()=>{}}/></section>);
    fireEvent.click(screen.getByRole("button",{name:"Project"}));
    const menu=screen.getByRole("menu");
    expect(menu.style.bottom).toBe("100%");
    expect(menu.style.maxHeight).toBe("150px");
    anchor=10;fireEvent.scroll(menu.closest("section")!);
    expect(menu.style.top).toBe("100%");
    expect(menu.style.maxHeight).toBe("166px");
    anchor=110;fireEvent.resize(window);
    expect(menu.style.bottom).toBe("100%");
  }finally{bounds.mockRestore();content.mockRestore();height.mockRestore();}
});
