const repo = 'badgujarkunal93-blip/rustpdf';
const api = 'https://api.github.com/repos/' + repo;
const latest = 'https://github.com/' + repo + '/releases/latest';
const formats = {
  installer: ['Windows installer', /^RustPDF-[\d.]+-Setup-x64\.exe$/i],
  portable: ['Portable ZIP', /^RustPDF-windows-x64-portable\.zip$/i],
  standalone: ['Standalone EXE', /^RustPDF-[\d.]+-Standalone-x64\.exe$/i],
  linux: ['Linux archive', /^RustPDF-linux-x64\.tar\.gz$/i],
  checksums: ['Checksums', /^SHA256SUMS\.txt$/i]
};
async function github(path) {
  const response = await fetch(api + path, {cache:'no-cache', signal:AbortSignal.timeout(8000)});
  if (!response.ok) throw new Error('GitHub unavailable');
  return response.json();
}
async function downloadTotal() {
  let total = 0;
  for (let page = 1; ; page++) {
    const releases = await github('/releases?per_page=100&page=' + page);
    for (const release of releases) {
      if (release.draft) continue;
      for (const asset of release.assets) {
        if (asset.state === 'uploaded' && /\.(apk|exe|zip|tar\.gz)$/i.test(asset.name)) {
          total += asset.download_count;
        }
      }
    }
    if (releases.length < 100) return total;
  }
}

// Keep the last published counts visible if GitHub is unavailable.
let lastCount = 0;
function refreshStats() {
  if (document.hidden || Date.now() - lastCount < 300000) return;
  lastCount = Date.now();
  github('').then(({stargazers_count: count}) => {
    if (!Number.isInteger(count)) return;
    document.querySelectorAll('[data-stars]').forEach(el => {
      el.textContent = count.toLocaleString();
    });
    document.querySelector('.repo-stats [data-stars]').parentElement.title = 'See GitHub stargazers';
  }).catch(() => {});
  downloadTotal().then(count => {
    if (!Number.isInteger(count)) return;
    const el = document.querySelector('[data-downloads]');
    el.textContent = count.toLocaleString();
    el.parentElement.title = 'App downloads across all GitHub releases, excluding checksums';
  }).catch(() => {});
}
refreshStats();
setInterval(refreshStats, 300000);
document.addEventListener('visibilitychange', refreshStats);

const dialog = document.querySelector('#support');
const proceed = document.querySelector('#continue');
const links = document.querySelectorAll('[data-kind]');
const setup = document.querySelector('#linux-setup');
function showSetup() {
  if (location.hash === '#linux-setup') setup.open = true;
}
showSetup();
window.addEventListener('hashchange', showSetup);
document.querySelector('a[href="#linux-setup"]').addEventListener('click', () => { setup.open = true; });
let lookup;
let checked = 0;
function refresh() {
  if (lookup && Date.now() - checked < 60000) return lookup;
  checked = Date.now();
  lookup = github('/releases/tags/v0.3.0').catch(() => null).then(release => {
    document.querySelector('#version').textContent = 'Windows v0.3.0';
    for (const link of links) {
      const kind = link.dataset.kind;
      const file = release?.assets.find(a => a.state === 'uploaded' && formats[kind][1].test(a.name));
      if (!file) continue;
      link.href = file.browser_download_url;
      const size = link.querySelector('small');
      if (size) size.textContent = (file.size / 1e6).toFixed(2) + ' MB ↓';
    }
  });
  return lookup;
}
refresh();
let pending;
let timer;

function updateCountdown() {
  if (!pending || !dialog.open) return;
  const seconds = Math.ceil((pending.deadline - Date.now()) / 1000);
  if (seconds > 0) {
    proceed.textContent = 'Download available in ' + seconds + 's';
  } else if (!pending.url) {
    proceed.textContent = 'Checking latest releaseâ€¦';
  } else {
    clearInterval(timer);
    proceed.href = pending.url;
    proceed.removeAttribute('aria-disabled');
    proceed.textContent = pending.url === latest ? 'View latest GitHub release â†—' : 'Download now â†“';
  }
}

for (const link of links) {
  if (link.dataset.kind === 'checksums') continue;
  link.addEventListener('click', async event => {
    if (!dialog.showModal) return;
    event.preventDefault();
    if (link.dataset.kind === "linux") setup.open = true;
    document.querySelector('#choice').textContent = formats[link.dataset.kind][0];
    const request = {deadline: Date.now() + 10000};
    pending = request;
    proceed.removeAttribute('href');
    proceed.setAttribute('aria-disabled', 'true');
    dialog.showModal();
    updateCountdown();
    timer = setInterval(updateCountdown, 250);
    await refresh();
    if (pending !== request) return;
    request.url = link.href;
    updateCountdown();
  });
}
document.addEventListener('visibilitychange', updateCountdown);
dialog.addEventListener('close', () => {
  clearInterval(timer);
  pending = null;
});
proceed.addEventListener('click', event => {
  if (!proceed.href) event.preventDefault();
  else dialog.close();
});
