// Preserve links shared before the walkthrough moved to Docs.
const oldSections = new Map([
  ['methodologies', 'how-it-works'], ['methodology', 'how-it-works'],
  ['cases', 'clickhouse'], ['evidence', 'evidence'], ['citations', 'verification'],
  ['grading', 'verification'], ['delivery', 'architecture'], ['watch-cycle', 'architecture'],
  ['results', 'results'], ['limits', 'replay'], ['try', 'first-review'], ['materials', 'reproduce'],
]);
function redirectDocs() {
  const topic = oldSections.get(location.hash.slice(1));
  if (topic) location.replace('docs/#' + topic);
}
window.addEventListener('hashchange', redirectDocs);
redirectDocs();

// Kansa v1 counts from the internal replay linked below the chart.
const recall = 25 / 31;
const precision = 110 / 119;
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
  f1: 'F1 combines P0/P1 recall and judged precision using their harmonic mean.',
  recall: 'Kansa found 25 of the 31 highest-priority issues in our sample.',
  precision: 'Of 119 comments, 80 matched a labeled issue and both judges accepted 30 more.',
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
