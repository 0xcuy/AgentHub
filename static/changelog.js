/* Public changelog category filtering. Kept external so the page needs no
   inline script and remains compatible with a strict script-src 'self' CSP. */
(() => {
  const buttons = Array.from(document.querySelectorAll('[data-filter]'));
  const entries = Array.from(document.querySelectorAll('.entry[data-category]'));
  const groups = Array.from(document.querySelectorAll('.date-group'));
  const count = document.getElementById('result-count');
  if (!buttons.length || !entries.length || !count) return;

  function label(filter) {
    const active = buttons.find((button) => button.dataset.filter === filter);
    return active ? active.textContent.trim() : 'All';
  }

  function apply(filter) {
    let visible = 0;
    entries.forEach((entry) => {
      const show = filter === 'all' || entry.dataset.category === filter;
      entry.hidden = !show;
      if (show) visible += 1;
    });
    groups.forEach((group) => {
      group.hidden = !Array.from(group.querySelectorAll('.entry[data-category]')).some((entry) => !entry.hidden);
    });
    buttons.forEach((button) => {
      button.setAttribute('aria-pressed', String(button.dataset.filter === filter));
    });
    const noun = visible === 1 ? 'entry' : 'entries';
    count.textContent = filter === 'all' ? `${visible} ${noun}` : `${visible} ${noun} · ${label(filter)}`;
  }

  buttons.forEach((button) => {
    button.addEventListener('click', () => apply(button.dataset.filter || 'all'));
  });
  apply('all');
})();
