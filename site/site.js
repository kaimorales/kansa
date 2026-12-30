const theme = document.querySelector('.theme');
const page = document.querySelector('.page');

function applyTheme(dark) {
  page.dataset.theme = dark ? 'dark' : 'light';
  theme.setAttribute('aria-pressed', String(dark));
}

applyTheme(false);
theme.hidden = false;
theme.onclick = () => applyTheme(page.dataset.theme !== 'dark');

function showPage() {
  const target = document.getElementById(location.hash.slice(1));
  const method = target?.closest('#methodologies');
  document.title = method ? 'Methodologies | Kansa' : 'Kansa | Open-source AI code review';
  const details = target?.closest('details');
  if (details) details.open = true;
  target?.focus({preventScroll: true});
  if (method && target.matches('h2,h3,summary,details')) target.scrollIntoView();
  else window.scrollTo(0, 0);
}
window.addEventListener('hashchange', showPage);
showPage();

const activity = document.querySelector('.sequence .options');
activity.onclick = event => {
  const choice = event.target.closest('button');
  if (!choice) return;
  activity.closest('figure').dataset.case = choice.dataset.choice;
  for (const button of activity.children) button.setAttribute('aria-pressed', button === choice);
};
activity.hidden = false;

// The bars contain counts before citation checks and the per-PR cap.
const threshold = document.querySelector('#threshold');
const bars = document.querySelectorAll('.histogram > div');
function filterScores() {
  const minimum = threshold.valueAsNumber;
  threshold.setAttribute('aria-valuetext', minimum + '%');
  document.querySelector('output[for="threshold"]').value = minimum + '%';
  let total = 0;
  let accepted = 0;
  for (const bar of bars) {
    const count = Number(bar.querySelector('b').textContent);
    const passes = Number(bar.querySelector('span').textContent) >= minimum;
    bar.classList.toggle('excluded', !passes);
    total += count;
    if (passes) accepted += count;
  }
  document.querySelector('#remaining').textContent = accepted + ' of ' + total + ' pass';
}
threshold.oninput = filterScores;
filterScores();
threshold.parentElement.hidden = false;

// Kansa counts from the pinned internal report below the chart.
const recall = 25 / 31;
const precision = 109 / 118;
const kansa = {
  name: 'Kansa',
  f1: 100 * 2 * recall * precision / (recall + precision),
  recall: 100 * recall,
  precision: 100 * precision,
};

// Validation Bench v0.1.0, retrieved 2026-12-29. Highest tested effort for each base model.
// https://validationbench.com/validation-bench/results.mjs?v=7
const published = [
  { name: 'Greptile v6 Apex', f1: 82.35, recall: 83.26, precision: 81.47 },
  { name: 'Greptile v6 Plus', f1: 81.30, recall: 76.21, precision: 87.12 },
  { name: 'Greptile v6 Base', f1: 76.25, recall: 69.75, precision: 84.09 },
  { name: 'Astra 6.3', f1: 76.96, recall: 69.60, precision: 86.06 },
  { name: 'Fable 5.2', f1: 66.50, recall: 78.71, precision: 57.57 },
  { name: 'Gemini 4 Neon', f1: 63.11, recall: 50.22, precision: 84.92 },
];

const metrics = {
  f1: 'F1 is the harmonic mean of P0/P1 recall and judged precision.',
  recall: 'P0/P1 recall is the share of the highest-priority bugs each reviewer found.',
  precision: 'Precision counts comments that matched a label or that both judges accepted after checking the code.',
};

const selector = document.querySelector('.metrics');
const chart = document.querySelector('#chart');
function showMetric(button) {
  const metric = button.dataset.score;
  for (const option of selector.children) option.setAttribute('aria-pressed', option === button);
  chart.setAttribute('aria-label', button.textContent + ' scores');
  const ranked = [kansa, ...published].sort((a, b) => b[metric] - a[metric]);
  const items = ranked.map(row => {
    const item = document.createElement('li');
    const label = document.createElement('span');
    const track = document.createElement('span');
    const value = document.createElement('span');
    label.textContent = row.name;
    if (row === kansa) item.className = 'internal';
    const percent = row[metric].toFixed(2) + '%';
    track.className = 'track';
    track.setAttribute('aria-hidden', 'true');
    track.style.setProperty('--score', percent);
    value.textContent = percent;
    item.append(label, track, value);
    return item;
  });
  chart.replaceChildren(...items);
  document.querySelector('.metric-info').textContent = metrics[metric];
}

selector.onclick = event => {
  const button = event.target.closest('button');
  if (button) showMetric(button);
};
showMetric(selector.querySelector('[aria-pressed="true"]'));
selector.hidden = false;
chart.hidden = false;
