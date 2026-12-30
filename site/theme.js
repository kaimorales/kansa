const theme = document.querySelector('.theme');
const page = document.querySelector('.page');

function applyTheme(dark) {
  page.dataset.theme = dark ? 'dark' : 'light';
  theme.setAttribute('aria-pressed', String(dark));
}

// Start in light mode and carry an explicit choice between pages in this tab.
let dark = false;
try { dark = sessionStorage.getItem('kansa-theme') === 'dark'; } catch {}
applyTheme(dark);
theme.hidden = false;
theme.onclick = () => {
  applyTheme(page.dataset.theme !== 'dark');
  try { sessionStorage.setItem('kansa-theme', page.dataset.theme); } catch {}
};
