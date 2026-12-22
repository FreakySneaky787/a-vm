// SPDX-License-Identifier: Apache-2.0
// The VM table: compact, sortable by every column, the state as a word.
import { useMemo, useState } from "react";
import {
  createColumnHelper,
  createSortedRowModel,
  rowSortingFeature,
  sortFn_alphanumeric,
  sortFn_basic,
  tableFeatures,
  useTable,
  type SortingState,
} from "@tanstack/react-table";
import type { VmSummary } from "../../api/types";
import { formatMemory, shortId } from "../format";
import { vmTexts as t } from "./texts";

const features = tableFeatures({
  rowSortingFeature,
  sortedRowModel: createSortedRowModel(),
  sortFns: { alphanumeric: sortFn_alphanumeric, basic: sortFn_basic },
});

const column = createColumnHelper<typeof features, VmSummary>();

const columns = column.columns([
  // The name cell is rendered as a button by the table (keyboard access).
  column.accessor("name", { header: t.columns.name, sortFn: "alphanumeric" }),
  column.accessor("state", {
    header: t.columns.state,
    sortFn: "alphanumeric",
    cell: (c) => <span className={`status-${c.getValue()}`}>{c.getValue()}</span>,
  }),
  column.accessor("guest_os", { header: t.columns.os, sortFn: "alphanumeric" }),
  column.accessor("vcpus", { header: t.columns.cpus, sortFn: "basic", meta: { num: true } }),
  column.accessor("memory_mib", {
    header: t.columns.memory,
    sortFn: "basic",
    meta: { num: true },
    cell: (c) => formatMemory(c.getValue()),
  }),
  column.accessor("id", {
    header: t.columns.id,
    sortFn: "alphanumeric",
    cell: (c) => <span className="mono">{shortId(c.getValue())}</span>,
  }),
]);

export function VmTable({
  vms,
  selected,
  onSelect,
}: {
  vms: VmSummary[];
  selected: string | null;
  onSelect: (id: string) => void;
}) {
  const [sorting, setSorting] = useState<SortingState>([{ id: "name", desc: false }]);
  const data = useMemo(() => vms, [vms]);
  const table = useTable({
    features,
    columns,
    data,
    state: { sorting },
    onSortingChange: setSorting,
    getRowId: (v) => v.id,
  });

  return (
    <table>
      <thead>
        {table.getHeaderGroups().map((group) => (
          <tr key={group.id}>
            {group.headers.map((h) => {
              const sorted = h.column.getIsSorted();
              const num = (h.column.columnDef.meta as { num?: boolean } | undefined)?.num;
              return (
                <th
                  key={h.id}
                  scope="col"
                  className={num ? "num" : undefined}
                  aria-sort={sorted === "asc" ? "ascending" : sorted === "desc" ? "descending" : "none"}
                >
                  <button
                    className="sort"
                    onClick={h.column.getToggleSortingHandler()}
                    title={t.sortBy(String(h.column.columnDef.header))}
                  >
                    {String(h.column.columnDef.header)}
                    {sorted === "asc" ? " ▲" : sorted === "desc" ? " ▼" : ""}
                  </button>
                </th>
              );
            })}
          </tr>
        ))}
      </thead>
      <tbody>
        {table.getRowModel().rows.map((row) => (
          <tr
            key={row.id}
            data-testid="vm-row"
            className={row.id === selected ? "selected" : undefined}
            aria-selected={row.id === selected}
            onClick={() => onSelect(row.id)}
          >
            {row.getAllCells().map((cell) => {
              const num = (cell.column.columnDef.meta as { num?: boolean } | undefined)?.num;
              const def = cell.column.columnDef.cell;
              if (cell.column.id === "name")
                return (
                  <td key={cell.id}>
                    <button
                      className="link"
                      aria-current={row.id === selected ? "true" : undefined}
                      onClick={(e) => {
                        e.stopPropagation();
                        onSelect(row.id);
                      }}
                    >
                      {String(cell.getValue())}
                    </button>
                  </td>
                );
              return (
                <td key={cell.id} className={num ? "num" : undefined}>
                  {typeof def === "function" ? def(cell.getContext()) : String(cell.getValue())}
                </td>
              );
            })}
          </tr>
        ))}
      </tbody>
    </table>
  );
}
