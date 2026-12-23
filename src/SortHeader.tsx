import { ArrowDown, ArrowUp, ArrowUpDown } from 'lucide-react';
import { nextSort, type Sort } from './gridView';

export function SortHeader({ column, label, sort, onSort, disabled, scope, description }: {
  column: number; label: string; sort?: Sort; onSort: (next?: Sort) => void;
  disabled?: boolean; scope: string; description?: string;
}) {
  const direction = sort?.column === column ? sort.direction : undefined;
  const Icon = direction === 'ascending' ? ArrowUp : direction ? ArrowDown : ArrowUpDown;
  const action = direction === 'ascending' ? '降序' : direction ? '恢复原顺序' : '升序';
  return <th scope="col" role="columnheader" aria-sort={direction} title={description}>
    <button className="sort-header" disabled={disabled} title={[label,description,`${scope} · ${action}`].filter(Boolean).join(' · ')}
      aria-label={`${label} · ${scope} · ${action}`} onClick={() => onSort(nextSort(sort,column))}>
      <span>{label}</span><Icon size={13} aria-hidden="true"/>
    </button>
  </th>;
}
