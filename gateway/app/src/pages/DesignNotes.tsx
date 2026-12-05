import design from "../../DESIGN.md?raw";
import { Markdown, headings, slug } from "@/lib/markdown";
import { useLayout } from "@/components/shell/layout";

export function DesignNotes() {
  const { w } = useLayout();
  const toc = headings(design);
  return (
    <div className="flex h-full min-h-0">
      {w >= 1100 && (
        <nav
          aria-label="目录"
          className="thin-scroll w-[220px] shrink-0 overflow-y-auto border-r border-line px-3 py-5"
        >
          <div className="mb-2 px-2 text-[11px] font-semibold text-fg-3">目录</div>
          {toc.map((t) => (
            <a
              key={t}
              href={`#${slug(t)}`}
              onClick={(e) => {
                e.preventDefault();
                document
                  .getElementById(slug(t))
                  ?.scrollIntoView({ behavior: "smooth", block: "start" });
              }}
              className="block truncate rounded-[6px] px-2 py-1 text-[12.5px] text-fg-2 hover:bg-hover hover:text-fg"
            >
              {t}
            </a>
          ))}
        </nav>
      )}
      <div className="thin-scroll min-w-0 flex-1 overflow-y-auto">
        <article className="mx-auto max-w-[780px] px-8 pt-6 pb-16">
          <Markdown source={design} />
        </article>
      </div>
    </div>
  );
}
