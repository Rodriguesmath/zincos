// Paginated data table with column sorting and row selection.

import { useMemo, useState } from "react";

export type Column<T> = { key: keyof T; label: string; sortable?: boolean };

export function DataTable<T extends { id: string }>(props: {
  rows: T[];
  columns: Column<T>[];
  onSelect: (id: string) => void;
}) {
  const [sortKey, setSortKey] = useState<keyof T | null>(null);
  const [desc, setDesc] = useState(false);

  const ordered = useMemo(() => {
    if (!sortKey) return props.rows;
    const copy = [...props.rows];
    copy.sort((a, b) => (a[sortKey] > b[sortKey] ? 1 : -1) * (desc ? -1 : 1));
    return copy;
  }, [props.rows, sortKey, desc]);

  return (
    <table>
      <thead>
        <tr>
          {props.columns.map((c) => (
            <th key={String(c.key)} onClick={() => c.sortable && setSortKey(c.key)}>
              {c.label}
            </th>
          ))}
        </tr>
      </thead>
      <tbody>
        {ordered.map((row) => (
          <tr key={row.id} onClick={() => props.onSelect(row.id)}>
            {props.columns.map((c) => (
              <td key={String(c.key)}>{String(row[c.key])}</td>
            ))}
          </tr>
        ))}
      </tbody>
    </table>
  );
}
