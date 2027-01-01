// The checkbox that picks every row of an autumn-view table.
//
// It listens on the document, so a table that htmx swaps in works at once.
(function () {
  'use strict';
  if (window.__autumnView) return;
  window.__autumnView = true;

  document.addEventListener('change', function (e) {
    var table = e.target.closest && e.target.closest('.autumn-view-table');
    if (!table || !e.target.matches('.autumn-view-pick input')) return;
    var all = table.querySelector('.autumn-view-pick-all');
    var rows = Array.from(table.querySelectorAll('td.autumn-view-pick input'));
    if (e.target === all) {
      rows.forEach(function (row) { row.checked = all.checked; });
      return;
    }
    var picked = rows.filter(function (row) { return row.checked; }).length;
    all.checked = picked === rows.length;
    all.indeterminate = picked > 0 && picked < rows.length;
  });
})();
