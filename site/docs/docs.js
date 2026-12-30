const activity = document.querySelector('.sequence .options');
activity.onclick = event => {
  const choice = event.target.closest('button');
  if (!choice) return;
  activity.closest('figure').dataset.case = choice.dataset.choice;
  for (const button of activity.children) button.setAttribute('aria-pressed', button === choice);
};
activity.hidden = false;

const contents = document.querySelector('.contents');
const toggle = contents.querySelector('button');
const topics = document.getElementById('topics');
const links = [...topics.querySelectorAll('a')];
const headings = links.map(link => document.getElementById(link.hash.slice(1)));
const currentLabel = toggle.querySelector('span');
let selected;

function setMenu(open) {
  toggle.setAttribute('aria-expanded', String(open));
}

toggle.hidden = false;
toggle.onclick = () => setMenu(toggle.getAttribute('aria-expanded') !== 'true');
topics.onclick = event => {
  if (event.target.closest('a')) setMenu(false);
};
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && toggle.getAttribute('aria-expanded') === 'true') {
    setMenu(false);
    toggle.focus();
  }
});
document.addEventListener('click', event => {
  if (!contents.contains(event.target)) setMenu(false);
});
contents.addEventListener('focusout', event => {
  if (event.relatedTarget && !contents.contains(event.relatedTarget)) setMenu(false);
});

// Highlight the last heading to cross the same inset used by fragment links.
function trackReading() {
  const inset = parseFloat(getComputedStyle(headings[0]).scrollMarginTop) + 2;
  const atEnd = window.scrollY + window.innerHeight >= document.documentElement.scrollHeight - 1;
  const index = atEnd ? links.length - 1 : headings.findLastIndex(h => h.getBoundingClientRect().top <= inset);
  const current = links[Math.max(0, index)];
  if (current === selected) return;
  selected?.removeAttribute('aria-current');
  current.setAttribute('aria-current', 'location');
  selected = current;
  currentLabel.textContent = current.textContent;
  if (!toggle.offsetWidth && !contents.matches(':focus-within')) {
    const top = current.offsetTop - contents.scrollTop;
    if (top < 0 || top + current.offsetHeight > contents.clientHeight) {
      contents.scrollTop = current.offsetTop - contents.clientHeight / 2;
    }
  }
}
window.addEventListener('scroll', trackReading, { passive: true });
window.addEventListener('resize', trackReading);
window.addEventListener('load', trackReading);
trackReading();

const copyIcon = '<svg viewBox="0 0 20 20" aria-hidden="true"><rect x="7" y="7" width="10" height="10" rx="2"/><path d="M12.5 4V3.5A1.5 1.5 0 0 0 11 2H4a2 2 0 0 0-2 2v7a1.5 1.5 0 0 0 1.5 1.5H4"/></svg>';
const doneIcon = '<svg viewBox="0 0 20 20" aria-hidden="true"><path d="m3 10 5 5 9-10"/></svg>';

for (const pre of document.querySelectorAll('pre:not(.query)')) {
  const wrapper = document.createElement('div');
  wrapper.className = 'snippet';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'copy';
  button.innerHTML = copyIcon;
  button.setAttribute('aria-label', 'Copy code');
  const status = document.createElement('span');
  status.className = 'copy-message';
  status.setAttribute('role', 'status');
  pre.replaceWith(wrapper, status);
  wrapper.append(pre, button);
  let reset;
  button.onclick = async () => {
    clearTimeout(reset);
    try {
      await navigator.clipboard.writeText(pre.textContent);
      button.innerHTML = doneIcon;
      button.setAttribute('aria-label', 'Copied');
    } catch {
      window.getSelection().selectAllChildren(pre);
      status.textContent = 'Code selected. Use your device’s Copy command.';
    }
    reset = setTimeout(() => {
      status.textContent = '';
      button.innerHTML = copyIcon;
      button.setAttribute('aria-label', 'Copy code');
    }, 2400);
  };
}
