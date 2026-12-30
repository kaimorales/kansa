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

// Validation Bench v0.1.0, retrieved 2026-12-29. No requests at page load.
// https://validationbench.com/validation-bench/results.mjs?v=7
// Columns: reviewer, tier/effort, P0/P1 recall, judged precision, F1, strict precision (%).
const greptile = [
  ['Greptile v6', 'Apex', 83.26, 81.47, 82.35, 47.53],
  ['Greptile v6', 'Plus', 76.21, 87.12, 81.3, 56.36],
  ['Greptile v6', 'Base', 69.75, 84.09, 76.25, 56.19],
  ['Greptile v5', 'Apex', 44.79, 83.21, 58.23, 70.08],
  ['Greptile v5', 'Plus', 43.32, 84.05, 57.17, 72.8],
  ['Greptile v5', 'Base', 30.54, 88.26, 45.38, 77.84],
];
const models = [
  ['Astra 6.2', 'xhigh', 76.8, 75.36, 76.07, 50.42],
  ['Astra 6.2', 'high', 73.86, 75.72, 74.78, 52.9],
  ['Astra 6.2', 'medium', 63.73, 79.01, 70.55, 60.49],
  ['Astra 6.2', 'low', 42.58, 77.2, 54.89, 64.86],
  ['Astra 6.3', 'xhigh', 69.6, 86.06, 76.96, 60.52],
  ['Astra 6.3', 'high', 64.9, 88.85, 75.01, 68.99],
  ['Astra 6.3', 'medium', 46.4, 90.69, 61.39, 75.92],
  ['Astra 6.3', 'low', 20.41, 85.24, 32.94, 72.38],
  ['Sol 6.2', 'xhigh', 68.72, 83.49, 75.39, 59.1],
  ['Sol 6.2', 'high', 67.11, 83.91, 74.57, 61.42],
  ['Sol 6.2', 'medium', 55.65, 85.48, 67.42, 66.39],
  ['Sol 6.2', 'low', 34.21, 84.89, 48.77, 72.21],
  ['Fable 5.2', 'xhigh', 78.71, 57.57, 66.5, 35.84],
  ['Fable 5.2', 'high', 69.16, 59.29, 63.84, 40.36],
  ['Fable 5.2', 'medium', 59.91, 50.34, 54.71, 35.53],
  ['Fable 5.2', 'low', 31.28, 56.03, 40.15, 47.32],
  ['Opus 5.5', 'xhigh', 72.54, 53.66, 61.69, 33.72],
  ['Opus 5.5', 'high', 57.56, 52.68, 55.01, 37.3],
  ['Opus 5.5', 'medium', 48.31, 48.26, 48.28, 33.88],
  ['Opus 5.5', 'low', 12.19, 50.19, 19.61, 41.29],
  ['Gemini 4 Neon', 'high', 50.22, 84.92, 63.11, 71.9],
  ['Gemini 4 Neon', 'medium', 33.92, 84.57, 48.42, 74.92],
  ['Gemini 4 Neon', 'low', 14.1, 88.52, 24.32, 81.97],
  ['Sonnet 5.5', 'Copilot CLI', 12.33, 73.21, 21.11, 59.52],
];

// Local Standard and stock Codex counts from the pinned report in Methodology.
function localScores(name, detail, found, matched, additional, comments) {
  const recall = found / 31;
  const precision = (matched + additional) / comments;
  const f1 = 2 * recall * precision / (recall + precision);
  return [name, detail, recall * 100, precision * 100, f1 * 100, matched / comments * 100];
}

const internal = [
  localScores('Kansa', 'Standard', 25, 79, 30, 118),
  localScores('Stock Codex', 'Astra 6.2 high', 24, 74, 34, 125),
];
const metrics = {
  recall: [2, 'P0/P1 recall measures how many critical and high-priority issues each reviewer found.'],
  precision: [3, 'Judged precision credits comments that match labeled issues or pass both model judges.'],
  f1: [4, 'F1 balances P0/P1 recall and judged precision using their harmonic mean.'],
  strict: [5, 'Strict precision counts only comments credited against the reference issues.'],
};

const selector = document.querySelector('.metrics');
const efforts = document.querySelector('#efforts');
function draw(id, rows, index) {
  const list = document.getElementById(id);
  const items = rows.map(row => {
    const [name, detail] = row;
    const item = document.createElement('li');
    const label = document.createElement('span');
    const setting = document.createElement('small');
    const track = document.createElement('span');
    const value = document.createElement('span');
    label.textContent = name + ' ';
    setting.textContent = detail;
    label.append(setting);
    const percent = row[index].toFixed(2) + '%';
    track.className = 'track';
    track.setAttribute('aria-hidden', 'true');
    track.style.setProperty('--score', percent);
    value.textContent = percent;
    item.append(label, track, value);
    return item;
  });
  list.replaceChildren(...items);
}

function updateGraphs() {
  const selected = selector.querySelector('[aria-pressed="true"]').dataset.score;
  const [index, description] = metrics[selected];
  const all = efforts.getAttribute('aria-expanded') === 'true';
  // The published rows for each model are ordered by decreasing effort.
  const visible = all ? models : models.filter(([name], i) => !i || name !== models[i - 1][0]);
  draw('internal', internal, index);
  draw('greptile', greptile, index);
  draw('models', visible, index);
  document.querySelector('.metric-info').textContent = description;
}
selector.onclick = event => {
  const active = event.target.closest('button');
  if (!active) return;
  for (const button of selector.children) button.setAttribute('aria-pressed', button === active);
  updateGraphs();
};
efforts.onclick = () => {
  const all = efforts.getAttribute('aria-expanded') !== 'true';
  efforts.setAttribute('aria-expanded', all);
  efforts.textContent = all ? 'Highest effort only' : 'Show all efforts';
  updateGraphs();
};
updateGraphs();
selector.hidden = false;
document.querySelector('#graphs').hidden = false;
