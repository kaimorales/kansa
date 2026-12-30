const theme = document.querySelector('.theme');
const page = document.querySelector('.page');
const system = matchMedia('(prefers-color-scheme: dark)');

function applyTheme(dark) {
  page.dataset.theme = dark ? 'dark' : 'light';
  theme.setAttribute('aria-pressed', String(dark));
}

applyTheme(system.matches);
theme.hidden = false;
theme.onclick = () => applyTheme(page.dataset.theme !== 'dark');
system.onchange = event => applyTheme(event.matches);

function showPage() {
  const method = location.hash === '#methodology';
  document.title = method ? 'Methodology — Kansa' : 'Kansa — Open-source code review';
  if (location.hash) document.querySelector(method ? '#methodology' : '#home').focus({preventScroll: true});
  window.scrollTo(0, 0);
}
window.addEventListener('hashchange', showPage);
showPage();
