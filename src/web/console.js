'use strict';
const el = id => document.getElementById(id);
const mode = document.body.dataset.mode;
const nav = document.createElement('nav');
nav.setAttribute('aria-label', 'Workspace');

function icon(name) {
  const paths = {
    tokens: 'M14 14a6 6 0 1 0-4-4l-8 8v4h4v-3h3v-3z M17 7h.01',
    import: 'M12 3v12m-5-5 5 5 5-5M4 15v5h16v-5',
    library: 'M3 6h7l2 2h9v12H3z',
    sql: 'M4 6l6 6-6 6m9 0h7',
    plus: 'M12 5v14M5 12h14',
    next: 'M9 5l7 7-7 7',
    back: 'M20 12H4m7-7-7 7 7 7'
  };
  const svg = document.createElementNS('http://www.w3.org/2000/svg','svg');
  const path = document.createElementNS(svg.namespaceURI,'path');
  svg.setAttribute('viewBox','0 0 24 24');
  svg.setAttribute('aria-hidden','true');
  path.setAttribute('d',paths[name]);
  svg.append(path);
  return svg;
}

function markPage(name) {
  for (const link of nav.children) {
    if (link.dataset.page === name) link.setAttribute('aria-current','page');
    else link.removeAttribute('aria-current');
  }
}

function header() {
  const wrap = document.createElement('div');
  wrap.className = 'wrap';
  wrap.innerHTML = `<div class="row"><div class="brand">
    <svg viewBox="0 0 36 36" aria-hidden="true">
      <path fill="currentColor" stroke="none" d="M1 6h19l5 5h10l-6 7h-6L13 30l1-9 6-6H9l-3-4h10l-2-1H5zM4 18h9l-4 4z"/>
    </svg>Hawk Log Server</div></div>`;
  wrap.firstChild.append(el('identity'));
  for (const [name, label] of Object.entries({tokens:'Tokens',import:'Import logs',library:'Library',sql:'SQL'})) {
    if (name === 'tokens' && mode !== 'team') continue;
    const link = document.createElement('a');
    link.href = name === 'tokens' ? '/tokens' : '/#'+name;
    link.dataset.page = name;
    link.append(icon(name),label);
    nav.append(link);
  }
  nav.hidden = mode === 'bearer';
  wrap.append(nav);
  document.querySelector('header').append(wrap);
}

header();
for (const button of document.querySelectorAll('[data-close]')) {
  button.onclick = () => button.closest('dialog').close();
}

async function copyText(element) {
  try {
    await navigator.clipboard.writeText(element.textContent);
    return 'Copied';
  } catch {
    const range = document.createRange();
    range.selectNodeContents(element);
    getSelection().removeAllRanges();
    getSelection().addRange(range);
    return 'Use Copy on the selected text';
  }
}

function tokenPage() {
  markPage('tokens');
  el('createToken').prepend(icon('plus'));
  el('createToken').onclick = () => el('issue').showModal();
  for (const button of document.querySelectorAll('[data-revoke]')) {
    const row = button.closest('.tokens');
    const name = row.querySelector('b').textContent;
    row.querySelector('.key').prepend(icon('tokens'));
    const time = row.querySelector('time');
    const date = new Date(Number(time.dataset.created));
    time.dateTime = date.toISOString();
    time.textContent = date.toLocaleDateString(undefined,{dateStyle:'medium'});
    button.setAttribute('aria-label','Revoke '+name);
    button.onclick = () => {
      el('revokeName').textContent = name;
      el('revoke').querySelector('[name=id]').value = button.dataset.revoke;
      el('revoke').showModal();
    };
  }
  const code = el('notice').querySelector('code');
  if (!code) return;
  el('secret').append(...el('notice').childNodes);
  el('copy').onclick = async () => {
    el('copy').textContent = await copyText(code);
  };
  const clearSecret = () => el('secret').replaceChildren();
  window.addEventListener('pagehide',clearSecret);
  el('issued').onclose = () => {
    clearSecret();
    location.replace('/tokens');
  };
  el('issued').showModal();
}
if (el('createToken')) tokenPage();
