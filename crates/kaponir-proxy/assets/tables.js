'use strict';

// Keep the page as the unit of selection/navigation. Only large pages window
// their DOM. The document remains the scroll container, including on mobile.
function pageSize(key) {
  const size = localStorage.getItem(key);
  return ['50','100','250','500','1000'].includes(size) ? size : '100';
}

function pageRows(body, count, makeRow, {columns, estimate, virtual, prepare}) {
  const table = body.closest('table');
  table.setAttribute('aria-rowcount', count + 1);
  const create = (index, context) => {
    const row = makeRow(index, context);
    row.setAttribute('aria-rowindex', index + 2);
    return row;
  };
  if (!virtual || !window.ResizeObserver) {
    const context = prepare?.();
    body.replaceChildren(...Array.from({length:count}, (_, index) => create(index, context)));
    return {reveal: index => body.rows[index], dispose() {}};
  }

  const mounted = new Map(), heights = new Array(count).fill(estimate);
  const offsets = [0];
  const recalculate = () => {
    for (let i=0; i<count; i++) offsets[i+1] = offsets[i] + heights[i];
  };
  recalculate();
  let frame = 0, disposed = false, previous = '';
  function schedule() {
    if (!frame && !disposed) frame = requestAnimationFrame(() => { frame = 0; paint(); });
  }
  const observer = new ResizeObserver(entries => {
    let changed = false;
    for (const entry of entries) {
      const index = Number(entry.target.getAttribute('aria-rowindex')) - 2;
      if (mounted.get(index) !== entry.target) continue;
      const height = entry.borderBoxSize?.[0]?.blockSize ?? entry.contentRect.height;
      if (height && heights[index] !== height) {
        heights[index] = height;
        changed = true;
      }
    }
    if (changed) recalculate();
    schedule();
  });
  const spacer = (start, end) => {
    const cell = h('td', {colspan:columns});
    cell.style.setProperty('height', (offsets[end] - offsets[start]) + 'px');
    return h('tr', {class:'table-spacer', 'aria-hidden':'true'}, cell);
  };
  function paint(target) {
    if (target == null && table.closest('[hidden]')) return;
    const rect = body.getBoundingClientRect();
    let first = 0, end = 0;
    const top = target == null ? -rect.top : offsets[target];
    const buffer = 480;
    // A collapsed group has no client width. Leave only the spacer in it.
    if (rect.width || target != null) {
      while (first < count && offsets[first+1] < top - buffer) first++;
      end = first;
      while (end < count && offsets[end] < top + innerHeight + buffer) end++;
    }
    const focused = document.activeElement?.closest('tr');
    const keep = focused?.parentNode === body ? Number(focused.getAttribute('aria-rowindex')) - 2 : -1;
    const signature = [first, end, keep, offsets[first], offsets[end], offsets[count]].join('/');
    if (signature === previous) return;
    previous = signature;
    const indices = new Set();
    for (let i=first; i<end; i++) indices.add(i);
    // Keep focus and its keyboard neighbours mounted even across a scroll jump.
    if (keep >= 0) for (let i=Math.max(0, keep-1); i<=Math.min(count-1, keep+1); i++) indices.add(i);
    for (const [i,row] of mounted) {
      if (!indices.has(i)) { observer.unobserve(row); mounted.delete(i); row.remove(); }
    }
    for (const node of body.querySelectorAll('.table-spacer')) node.remove();
    let cursor = 0, next = body.firstElementChild, context;
    for (const i of [...indices].sort((a,b) => a-b)) {
      if (i > cursor) body.insertBefore(spacer(cursor, i), next);
      if (!mounted.has(i)) {
        context ??= prepare?.();
        const row = create(i, context);
        mounted.set(i, row);
        body.insertBefore(row, next);
        observer.observe(row);
      }
      next = mounted.get(i).nextElementSibling;
      cursor = i+1;
    }
    if (cursor < count) body.append(spacer(cursor, count));
  }
  observer.observe(table);
  window.addEventListener('scroll', schedule, {passive:true});
  window.addEventListener('resize', schedule);
  body.addEventListener('focusin', schedule);
  body.addEventListener('focusout', schedule);
  body.append(spacer(0, count));
  paint();
  return {
    refresh: paint,
    reveal(index) {
      if (index < 0 || index >= count) return;
      if (!mounted.has(index)) paint(index);
      return mounted.get(index);
    },
    dispose() {
      disposed = true;
      cancelAnimationFrame(frame);
      observer.disconnect();
      window.removeEventListener('scroll', schedule);
      window.removeEventListener('resize', schedule);
      body.removeEventListener('focusin', schedule);
      body.removeEventListener('focusout', schedule);
    }
  };
}
