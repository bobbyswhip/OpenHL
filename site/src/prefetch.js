// Tab switches without a wait: a page of this site is fetched when the pointer rests on a link
// to it, a finger touches one or the keyboard focuses one, so the click finds it ready.
const done = new Set([location.pathname]);
const warm = (e) => {
  const a = e.target.closest?.('a[href]');
  if (!a || a.target || a.origin !== location.origin || !a.pathname.endsWith('/') || done.has(a.pathname)) return;
  done.add(a.pathname);
  const link = document.createElement('link');
  link.rel = 'prefetch';
  link.href = a.pathname;
  document.head.append(link);
};
for (const type of ['pointerover', 'touchstart', 'focusin']) document.addEventListener(type, warm, { passive: true });
