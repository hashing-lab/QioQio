import * as React from "react";
import { ArrowDown, ArrowUp, Columns3 } from "lucide-react";
import { cn } from "@/lib/cn";
import { FloatingMenu, type MenuEntry } from "@/components/ui/menu";
import {
  canHideColumn,
  computeColumnWidths,
  defaultTablePrefs,
  isResizableColumn,
  loadTablePrefs,
  resizeAdjacentColumns,
  resolveVisibleColumns,
  saveTablePrefs,
  toggleColumnVisibility,
  type TableColumnPrefs,
  type TableColumnSpec,
} from "@/core/tableColumns";

export type DataTableColumn<T> = TableColumnSpec & {
  align?: "left" | "right";
  sortable?: boolean;
  headerClassName?: string;
  cellClassName?: string;
  renderHeader?: () => React.ReactNode;
  renderCell: (row: T, index: number) => React.ReactNode;
};

export type DataTableSort = { id: string; desc: boolean } | null;

export function useTableColumnPrefs(tableId: string, columns: readonly TableColumnSpec[]) {
  const specsKey = columns
    .map(
      (c) =>
        `${c.id}:${c.defaultVisible ?? true}:${c.hideable ?? true}:${c.resizable ?? true}:${c.fixedPx ?? ""}:${c.defaultWeight ?? ""}:${c.minPx ?? ""}`,
    )
    .join("|");

  const specsRef = React.useRef(columns);
  specsRef.current = columns;

  const [prefs, setPrefs] = React.useState<TableColumnPrefs>(() =>
    loadTablePrefs(tableId, columns),
  );
  const prefsRef = React.useRef(prefs);
  prefsRef.current = prefs;

  React.useEffect(() => {
    setPrefs(loadTablePrefs(tableId, specsRef.current));
  }, [tableId, specsKey]);

  const visibleColumns = React.useMemo(
    () => resolveVisibleColumns(columns, prefs.visibility),
    [columns, prefs.visibility],
  );

  const widths = React.useMemo(
    () => computeColumnWidths(visibleColumns, prefs.weights),
    [visibleColumns, prefs.weights],
  );

  const toggleColumn = React.useCallback(
    (colId: string) => {
      const nextVis = toggleColumnVisibility(
        specsRef.current,
        prefsRef.current.visibility,
        colId,
      );
      if (nextVis === prefsRef.current.visibility) return;
      const next: TableColumnPrefs = { ...prefsRef.current, visibility: nextVis };
      prefsRef.current = next;
      setPrefs(next);
      saveTablePrefs(tableId, next);
    },
    [tableId],
  );

  const setWeights = React.useCallback(
    (weights: Record<string, number>, persist = true) => {
      const next: TableColumnPrefs = { ...prefsRef.current, weights };
      prefsRef.current = next;
      setPrefs(next);
      if (persist) saveTablePrefs(tableId, next);
    },
    [tableId],
  );

  const resetPrefs = React.useCallback(() => {
    const next = defaultTablePrefs(specsRef.current);
    prefsRef.current = next;
    setPrefs(next);
    saveTablePrefs(tableId, next);
  }, [tableId]);

  const buildColumnMenuEntries = React.useCallback((): MenuEntry[] => {
    const specs = specsRef.current;
    const vis = prefsRef.current.visibility;
    const toggleables = specs.filter((c) => c.hideable !== false);
    const items: MenuEntry[] = toggleables.map((col) => {
      const isVisible =
        vis[col.id] !== undefined ? vis[col.id] : col.defaultVisible !== false;
      const allowHide = canHideColumn(specs, vis, col.id);
      return {
        type: "checkbox",
        label: col.label,
        checked: isVisible,
        disabled: isVisible && !allowHide,
        onCheckedChange: () => toggleColumn(col.id),
      };
    });

    return [
      { type: "label", label: "显示列" },
      ...items,
      { type: "separator" },
      {
        type: "item",
        label: "恢复默认列与列宽",
        onSelect: resetPrefs,
      },
    ];
  }, [toggleColumn, resetPrefs]);

  return {
    prefs,
    visibleColumns,
    widths,
    toggleColumn,
    setWeights,
    resetPrefs,
    buildColumnMenuEntries,
  };
}

export function DataTable<T>({
  tableId,
  columns,
  rows,
  rowKey,
  stickyHeader = false,
  sort,
  onSortChange,
  onRowClick,
  rowClassName,
  rowProps,
  getRowContextMenu,
  onRowContextMenu,
  tableClassName,
  containerClassName,
  headerRowClassName,
  empty,
  footer,
  columnPrefs,
}: {
  tableId: string;
  columns: readonly DataTableColumn<T>[];
  rows: readonly T[];
  rowKey: (row: T, index: number) => string;
  stickyHeader?: boolean;
  sort?: DataTableSort;
  onSortChange?: (next: DataTableSort) => void;
  onRowClick?: (row: T, index: number) => void;
  rowClassName?: (row: T, index: number) => string | undefined;
  rowProps?: (row: T, index: number) => React.HTMLAttributes<HTMLTableRowElement>;
  getRowContextMenu?: (row: T, index: number) => MenuEntry[];
  onRowContextMenu?: (e: React.MouseEvent, row: T, index: number) => void;
  tableClassName?: string;
  containerClassName?: string;
  headerRowClassName?: string;
  empty?: React.ReactNode;
  footer?: React.ReactNode;
  columnPrefs?: ReturnType<typeof useTableColumnPrefs>;
}) {
  const internalPrefs = useTableColumnPrefs(tableId, columns);
  const controller = columnPrefs ?? internalPrefs;
  const visibleSet = React.useMemo(
    () => new Set(controller.visibleColumns.map((c) => c.id)),
    [controller.visibleColumns],
  );
  const visibleColumns = React.useMemo(
    () => columns.filter((c) => visibleSet.has(c.id)),
    [columns, visibleSet],
  );
  const widths = controller.widths;

  const tableRef = React.useRef<HTMLTableElement>(null);
  const [resizingId, setResizingId] = React.useState<string | null>(null);
  const [menuState, setMenuState] = React.useState<
    | { x: number; y: number; kind: "header" }
    | { x: number; y: number; kind: "row"; row: T; index: number }
    | null
  >(null);

  const startResize = (
    e: React.PointerEvent<HTMLDivElement>,
    leftId: string,
    rightId: string,
  ) => {
    if (e.button !== 0) return;
    e.preventDefault();
    e.stopPropagation();

    const tableWidth = tableRef.current?.getBoundingClientRect().width ?? 680;
    const totalFixedPx = visibleColumns.reduce(
      (acc, c) => acc + (!isResizableColumn(c) && c.fixedPx != null ? c.fixedPx : 0),
      0,
    );
    const totalResizablePx = Math.max(80, tableWidth - totalFixedPx);
    const startX = e.clientX;
    const startWeights = { ...controller.prefs.weights };
    let latestWeights = startWeights;

    setResizingId(leftId);
    const prevCursor = document.body.style.cursor;
    const prevSelect = document.body.style.userSelect;
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";

    const onMove = (moveEvent: PointerEvent) => {
      const deltaPx = moveEvent.clientX - startX;
      latestWeights = resizeAdjacentColumns({
        visibleCols: visibleColumns,
        weights: startWeights,
        leftId,
        rightId,
        deltaPx,
        totalResizablePx,
      });
      controller.setWeights(latestWeights, false);
    };

    const cleanup = () => {
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevSelect;
      setResizingId(null);
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("pointercancel", onUp);
    };

    const onUp = () => {
      controller.setWeights(latestWeights, true);
      cleanup();
    };

    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("pointercancel", onUp);
  };

  const handleSortClick = (col: DataTableColumn<T>) => {
    if (!col.sortable || !onSortChange) return;
    if (!sort || sort.id !== col.id) {
      onSortChange({ id: col.id, desc: false });
    } else if (!sort.desc) {
      onSortChange({ id: col.id, desc: true });
    } else {
      onSortChange(null);
    }
  };

  const menuEntries = React.useMemo((): MenuEntry[] => {
    if (!menuState) return [];
    if (menuState.kind === "row" && getRowContextMenu) {
      const rowEntries = getRowContextMenu(menuState.row, menuState.index);
      return [
        ...rowEntries,
        { type: "separator" },
        {
          type: "sub",
          label: "显示列",
          icon: <Columns3 />,
          entries: controller.buildColumnMenuEntries(),
        },
      ];
    }
    return controller.buildColumnMenuEntries();
  }, [menuState, getRowContextMenu, controller]);

  return (
    <div className={cn("w-full overflow-x-hidden", containerClassName)}>
      <table
        ref={tableRef}
        className={cn("w-full table-fixed border-collapse text-[12.5px]", tableClassName)}
      >
        <colgroup>
          {visibleColumns.map((col) => (
            <col key={col.id} style={{ width: widths[col.id] }} />
          ))}
        </colgroup>
        <thead
          className={cn(stickyHeader && "sticky top-0 z-10 bg-raised/95 backdrop-blur")}
          onContextMenu={(e) => {
            e.preventDefault();
            e.stopPropagation();
            setMenuState({ x: e.clientX, y: e.clientY, kind: "header" });
          }}
        >
          <tr
            className={cn(
              "h-8 border-b border-line text-left text-[11px] text-fg-3",
              headerRowClassName,
            )}
          >
            {visibleColumns.map((col, idx) => {
              const nextResizable = isResizableColumn(col)
                ? visibleColumns.slice(idx + 1).find(isResizableColumn)
                : undefined;
              const sorted = sort?.id === col.id ? sort : null;
              const headerContent = col.renderHeader ? col.renderHeader() : col.label;
              return (
                <th
                  key={col.id}
                  style={{ width: widths[col.id] }}
                  className={cn(
                    "relative overflow-hidden px-3 font-medium select-none",
                    col.align === "right" && "text-right",
                    col.headerClassName,
                  )}
                >
                  {col.sortable && onSortChange ? (
                    <button
                      type="button"
                      onClick={() => handleSortClick(col)}
                      className={cn(
                        "inline-flex max-w-full cursor-pointer items-center gap-1 truncate hover:text-fg",
                        col.align === "right" && "ml-auto flex-row-reverse",
                      )}
                    >
                      <span className="truncate">{headerContent}</span>
                      {sorted ? (
                        sorted.desc ? (
                          <ArrowDown className="size-3 shrink-0" />
                        ) : (
                          <ArrowUp className="size-3 shrink-0" />
                        )
                      ) : null}
                    </button>
                  ) : (
                    <div
                      className={cn(
                        "truncate",
                        col.align === "right" && "text-right",
                      )}
                    >
                      {headerContent}
                    </div>
                  )}

                  {nextResizable && (
                    <div
                      role="separator"
                      aria-orientation="vertical"
                      aria-label={`调整 ${col.label} 列宽`}
                      title="拖拽调整列宽，双击恢复默认"
                      onPointerDown={(e) => startResize(e, col.id, nextResizable.id)}
                      onDoubleClick={(e) => {
                        e.preventDefault();
                        e.stopPropagation();
                        controller.resetPrefs();
                      }}
                      className="group/resize absolute top-0 right-0 z-10 flex h-full w-2.5 translate-x-1/2 cursor-col-resize items-center justify-center touch-none"
                    >
                      <span
                        className={cn(
                          "h-3.5 w-[1.5px] rounded-full transition-colors",
                          resizingId === col.id
                            ? "bg-accent"
                            : "bg-transparent group-hover/resize:bg-fg-3/50",
                        )}
                      />
                    </div>
                  )}
                </th>
              );
            })}
          </tr>
        </thead>
        {rows.length > 0 && (
          <tbody className="divide-y divide-line">
            {rows.map((row, rowIdx) => {
              const extraProps = rowProps?.(row, rowIdx);
              return (
                <tr
                  key={rowKey(row, rowIdx)}
                  {...extraProps}
                  onClick={(e) => {
                    extraProps?.onClick?.(e);
                    onRowClick?.(row, rowIdx);
                  }}
                  onContextMenu={(e) => {
                    extraProps?.onContextMenu?.(e);
                    if (e.defaultPrevented) return;
                    if (onRowContextMenu) {
                      onRowContextMenu(e, row, rowIdx);
                      return;
                    }
                    e.preventDefault();
                    setMenuState({
                      x: e.clientX,
                      y: e.clientY,
                      kind: "row",
                      row,
                      index: rowIdx,
                    });
                  }}
                  className={cn(
                    "cursor-default hover:bg-hover",
                    rowClassName?.(row, rowIdx),
                    extraProps?.className,
                  )}
                >
                  {visibleColumns.map((col) => (
                    <td
                      key={col.id}
                      className={cn(
                        "overflow-hidden px-3 whitespace-nowrap",
                        col.align === "right" && "text-right",
                        col.cellClassName,
                      )}
                    >
                      {col.renderCell(row, rowIdx)}
                    </td>
                  ))}
                </tr>
              );
            })}
          </tbody>
        )}
      </table>
      {rows.length === 0 && empty}
      {footer}

      <FloatingMenu
        open={menuState !== null}
        anchorPoint={menuState ? { x: menuState.x, y: menuState.y } : null}
        onOpenChange={(open) => {
          if (!open) setMenuState(null);
        }}
        entries={menuEntries}
      />
    </div>
  );
}
