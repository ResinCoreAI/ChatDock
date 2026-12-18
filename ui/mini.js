'use strict';

// 1.9 mini chat: the title strip of the small window one chat can float in (mini.rs). Pressing on
// the strip (not a button) moves the window; the buttons step the see-through, change the size,
// let clicks go through, put the chat back in the panel or close.
const bar = document.getElementById('bar');
let lang = '';

for (const el of document.querySelectorAll('[data-icon]')) el.innerHTML = window.iconHTML(el.dataset.icon);

chatdock.on('mini:state', (s) => {
  if (s.lang !== lang) {
    lang = s.lang;
    i18n.set(lang);
    i18n.apply();
    for (const b of document.querySelectorAll('button[title]')) b.setAttribute('aria-label', b.title);
  }
  document.documentElement.dataset.accent = s.accent || 'blue';
  document.documentElement.dataset.theme = s.theme || 'system';
  document.getElementById('icon').innerHTML = window.iconHTML(s.icon);
  document.getElementById('name').textContent = s.name;
  document.getElementById('pct').textContent = s.opacity < 100 ? `${s.opacity}%` : '';
  // "clicks go through" is on: its button shows it (pressing it again turns it off)
  document.querySelector('[data-cmd="mini:through"]').setAttribute('aria-pressed', s.through ? 'true' : 'false');
});

bar.addEventListener('mousedown', (e) => {
  if (e.button !== 0 || e.target.closest('button')) return;
  chatdock.send('mini:drag');
});

// the frame's edges and corners: Windows resizes the window while the mouse is held
for (const el of document.querySelectorAll('.rs')) {
  el.addEventListener('mousedown', (e) => {
    if (e.button === 0) chatdock.send('mini:resize', el.dataset.dir);
  });
}

bar.addEventListener('click', (e) => {
  const b = e.target.closest('button[data-cmd]');
  if (b) chatdock.send(b.dataset.cmd);
});

chatdock.send('ui:ready');
