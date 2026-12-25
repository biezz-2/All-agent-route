window.addEventListener('DOMContentLoaded', () => {
if (window.lucide && typeof window.lucide.createIcons === 'function') {
window.lucide.createIcons();
}
});
window.addEventListener('load', () => {
if (window.lucide && typeof window.lucide.createIcons === 'function') {
window.lucide.createIcons();
}
});
const heroSection = document.getElementById('hero-section');
const heroSpotlight = document.getElementById('hero-spotlight');
if (heroSection && heroSpotlight) {
heroSection.addEventListener('pointermove', (e) => {
const rect = heroSection.getBoundingClientRect();
const x = ((e.clientX - rect.left) / rect.width) * 100;
const y = ((e.clientY - rect.top) / rect.height) * 100;
heroSpotlight.style.setProperty('--mx', x.toFixed(1) + '%');
heroSpotlight.style.setProperty('--my', y.toFixed(1) + '%');
});
}
const revealEls = document.querySelectorAll('.reveal');
const observer = new IntersectionObserver((entries) => {
entries.forEach((entry) => {
if (entry.isIntersecting) {
entry.target.classList.add('is-visible');
observer.unobserve(entry.target);
}
});
}, { threshold: 0.14 });
revealEls.forEach((el) => observer.observe(el));
const barChartEl = document.getElementById('hero-bar-chart');
if (barChartEl) {
const bars = [
{ day: 'T0', h: 78, hi: true },
{ day: 'T1', h: 52, hi: false },
{ day: 'T2', h: 24, hi: false },
{ day: 'SCH', h: 64, hi: true },
{ day: 'ART', h: 42, hi: false },
{ day: 'OAU', h: 88, hi: true },
{ day: 'AUD', h: 70, hi: false }
];
bars.forEach((b) => {
const col = document.createElement('div');
col.className = 'bar-col';
const fill = document.createElement('div');
fill.className = 'bar-fill' + (b.hi ? ' highlight' : '');
fill.style.height = '0%';
const label = document.createElement('span');
label.className = 'bar-day';
label.textContent = b.day;
col.appendChild(fill);
col.appendChild(label);
barChartEl.appendChild(col);
setTimeout(() => { fill.style.height = b.h + '%'; }, 240);
});
}
const INSPECTOR_DATA = {
search_tools: {
badge: 'TIER 0 · DISCOVERY',
caption: 'Mencari tool relevan lewat kata kunci tanpa memuat seluruh katalog ke konteks agent.',
code: `<span class="c-muted">// Request → OmniGate</span>
{
<span class="c-key">"tool"</span>: <span class="c-str">"search_tools"</span>,
<span class="c-key">"arguments"</span>: { <span class="c-key">"query"</span>: <span class="c-str">"github commit"</span>, <span class="c-key">"limit"</span>: 5 }
}
<span class="c-muted">// Compact Catalog</span>
[
{ <span class="c-key">"id"</span>: <span class="c-str">"github::get_file_contents"</span>, <span class="c-key">"tier"</span>: 0 },
{ <span class="c-key">"id"</span>: <span class="c-str">"github::push_files"</span>, <span class="c-key">"tier"</span>: 1 }
]`
},
describe_tool: {
badge: 'SCHEMA VERIFIED',
caption: 'Mengambil JSON schema lengkap tepat sebelum eksekusi tool.',
code: `<span class="c-muted">// Request → OmniGate</span>
{
<span class="c-key">"tool"</span>: <span class="c-str">"describe_tool"</span>,
<span class="c-key">"arguments"</span>: { <span class="c-key">"tool_id"</span>: <span class="c-str">"github::get_file_contents"</span> }
}
<span class="c-muted">// Result</span>
{
<span class="c-key">"status"</span>: <span class="c-str">"ACTIVE"</span>,
<span class="c-key">"hash"</span>: <span class="c-str">"RFC8785_LOCKED_OK"</span>
}`
},
invoke_read: {
badge: 'TIER 0 · ALLOWED',
caption: 'Eksekusi baca aman tanpa mutasi state di server upstream.',
code: `<span class="c-muted">// Request → OmniGate</span>
{
<span class="c-key">"tool"</span>: <span class="c-str">"invoke_read"</span>,
<span class="c-key">"server_id"</span>: <span class="c-str">"github"</span>,
<span class="c-key">"tool_name"</span>: <span class="c-str">"get_file_contents"</span>
}
<span class="c-muted">// tier=0 ✓ | audit_logs ✓</span>`
},
invoke_write: {
badge: 'TIER 1 · GRANT',
caption: 'Operasi tulis memerlukan otorisasi exact per client dan tercatat penuh.',
code: `<span class="c-muted">// Request → OmniGate</span>
{
<span class="c-key">"tool"</span>: <span class="c-str">"invoke_write"</span>,
<span class="c-key">"server_id"</span>: <span class="c-str">"github"</span>,
<span class="c-key">"tool_name"</span>: <span class="c-str">"push_files"</span>
}
<span class="c-muted">// branch=gh-pages | grant=OK ✓</span>`
},
invoke_destructive: {
badge: 'TIER 2 · APPROVAL',
caption: 'Tindakan destruktif atau eksternal ditahan sampai disetujui admin manusia.',
code: `<span class="c-muted">// Request → OmniGate</span>
{
<span class="c-key">"tool"</span>: <span class="c-str">"invoke_destructive"</span>,
<span class="c-key">"server_id"</span>: <span class="c-str">"stitch"</span>,
<span class="c-key">"tool_name"</span>: <span class="c-str">"create_project"</span>
}
<span class="c-muted">// status: PENDING_HUMAN_APPROVAL</span>`
},
read_artifact: {
badge: 'GOVERNOR · 12K',
caption: 'Membaca potongan output besar yang disimpan governor (TTL 24 jam).',
code: `<span class="c-muted">// Request → OmniGate</span>
{
<span class="c-key">"tool"</span>: <span class="c-str">"read_artifact"</span>,
<span class="c-key">"artifact_id"</span>: <span class="c-str">"art_8f2a...c19d"</span>,
<span class="c-key">"limit"</span>: 12000
}
<span class="c-muted">// chmod 600 | path-traversal guarded ✓</span>`
}
};
const outputEl = document.getElementById('inspector-output');
const captionEl = document.getElementById('inspector-caption');
const badgeEl = document.getElementById('inspector-badge');
function renderInspector(key) {
const item = INSPECTOR_DATA[key];
if (!item) return;
outputEl.innerHTML = item.code;
captionEl.textContent = item.caption;
badgeEl.textContent = item.badge;
}
renderInspector('search_tools');
document.querySelectorAll('.meta-pill-btn').forEach((btn) => {
btn.addEventListener('click', () => {
document.querySelectorAll('.meta-pill-btn').forEach((b) => {
b.classList.remove('active');
b.setAttribute('aria-selected', 'false');
});
btn.classList.add('active');
btn.setAttribute('aria-selected', 'true');
renderInspector(btn.dataset.tool);
});
});
const orbitTooltip = document.getElementById('orbit-tooltip');
document.querySelectorAll('.orbit-node').forEach((node) => {
node.addEventListener('mouseenter', () => {
orbitTooltip.textContent = node.dataset.info;
orbitTooltip.style.color = '#ffffff';
});
node.addEventListener('mouseleave', () => {
orbitTooltip.textContent = 'Arahkan kursor ke node untuk melihat peran & koneksi';
orbitTooltip.style.color = '#a7a7a7';
});
});
const approvalMock = document.getElementById('approval-mock');
const approvalCountEl = document.getElementById('approval-count');
let pendingCount = 2;
if (approvalMock) {
approvalMock.addEventListener('click', (e) => {
const btn = e.target.closest('button[data-action]');
if (!btn) return;
const row = btn.closest('.approval-row');
if (!row) return;
const action = btn.dataset.action;
const actionsWrap = row.querySelector('.approval-actions');
actionsWrap.innerHTML = action === 'approve'
? '<span class="mono-tag accent">APPROVED</span>'
: '<span class="mono-tag">REJECTED</span>';
pendingCount = Math.max(0, pendingCount - 1);
approvalCountEl.textContent = pendingCount + ' pending';
});
}
const DASH_TABLES = {
upstreams: {
headers: ['Server ID', 'Transport', 'Auth', 'Status'],
rows: [
['<code>github-biezz-2</code>', 'Streamable HTTP', 'Token / Bearer', '<span class="mono-tag accent">ACTIVE</span>'],
['<code>stitch</code>', 'Streamable HTTP', 'OAuth / DCR', '<span class="mono-tag accent">ACTIVE</span>'],
['<code>server-ops</code>', 'In-process', 'Fail-closed Admin', '<span class="mono-tag">GUARDED</span>'],
['<code>figma-official</code>', 'Streamable HTTP', 'OAuth (Catalog 403)', '<span class="mono-tag">POLICY</span>']
]
},
audit: {
headers: ['Meta-Tool', 'Tier', 'Atribusi', 'Hasil'],
rows: [
['<code>search_tools</code>', 'Tier 0', 'client_id + session_id', '<span class="mono-tag accent">OK</span>'],
['<code>invoke_read</code>', 'Tier 0', 'secrets redacted', '<span class="mono-tag accent">OK</span>'],
['<code>invoke_write</code>', 'Tier 1', 'exact grant check', '<span class="mono-tag accent">OK</span>'],
['<code>invoke_destructive</code>', 'Tier 2', 'oauth:* self-approval', '<span class="mono-tag">DENIED</span>']
]
},
structure: {
headers: ['Path', 'Peran', 'Stack / Catatan'],
rows: [
['<code>rust/app/</code>', 'Gateway Rust native', 'axum 0.8 · tokio · rusqlite WAL · aes-gcm'],
['<code>rust/app/src/upstream_oauth/</code>', 'Upstream OAuth 2.0', 'RFC 9728/8414 · DCR · PKCE S256'],
['<code>rust/app/src/dashboard_app.html</code>', 'Admin Dashboard SPA', 'Connect/Reconnect/Disconnect OAuth'],
['<code>docs/upstream-oauth/</code>', 'Desain &amp; contoh config', 'servers.example.yaml (tanpa rahasia)']
]
}
};
const dashTable = document.getElementById('dash-table');
function renderDashTable(key) {
const data = DASH_TABLES[key];
if (!data || !dashTable) return;
const thead = '<thead><tr>' + data.headers.map((h) => `<th>${h}</th>`).join('') + '</tr></thead>';
const tbody = '<tbody>' + data.rows.map((r) => '<tr>' + r.map((c) => `<td>${c}</td>`).join('') + '</tr>').join('') + '</tbody>';
dashTable.innerHTML = thead + tbody;
}
renderDashTable('upstreams');
document.querySelectorAll('.dash-tab-btn').forEach((btn) => {
btn.addEventListener('click', () => {
document.querySelectorAll('.dash-tab-btn').forEach((b) => b.classList.remove('active'));
btn.classList.add('active');
renderDashTable(btn.dataset.dash);
});
});
const TOOL_CATALOG = [
{ id: 'github::get_file_contents', tier: 'TIER 0', tags: 'github read file repo', desc: 'Membaca isi file atau direktori dari repositori GitHub.' },
{ id: 'github::push_files', tier: 'TIER 1', tags: 'github write commit push', desc: 'Mendorong beberapa file sekaligus dalam satu commit.' },
{ id: 'stitch::create_project', tier: 'TIER 2', tags: 'stitch design tier 2 approval', desc: 'Membuat proyek desain Stitch (memerlukan approval manusia).' },
{ id: 'oauth::upstream_connect', tier: 'TIER 1', tags: 'oauth pkce aes dcr', desc: 'Discovery RFC 9728/8414, DCR, PKCE S256, dan simpan token terenkripsi.' },
{ id: 'governor::read_artifact', tier: 'TIER 0', tags: 'artifact output governor 12k', desc: 'Membaca bertahap output besar (maks 12.000 karakter, TTL 24 jam).' },
{ id: 'audit::list_logs', tier: 'TIER 0', tags: 'audit log security', desc: 'Meninjau catatan panggilan dan penolakan izin dengan redaksi rahasia.' }
];
const searchInput = document.getElementById('tool-search-input');
const searchResults = document.getElementById('search-results');
const searchCount = document.getElementById('search-count');
function renderSearch(q) {
const needle = (q || '').trim().toLowerCase();
const filtered = TOOL_CATALOG.filter((t) =>
!needle || t.id.toLowerCase().includes(needle) || t.desc.toLowerCase().includes(needle) || t.tags.includes(needle) || t.tier.toLowerCase().includes(needle)
);
searchCount.textContent = filtered.length + ' hasil';
searchResults.innerHTML = filtered.length
? filtered.map((t) => `
<div class="result-item">
<div class="result-top">
<code>${t.id}</code>
<span class="mono-tag ${t.tier === 'TIER 2' ? 'accent' : ''}">${t.tier}</span>
</div>
<p class="result-desc">${t.desc}</p>
</div>
`).join('')
: '<p style="font-size:13px;color:var(--color-mist);grid-column:1/-1;">Tidak ada tool yang cocok dengan kata kunci tersebut.</p>';
}
renderSearch('');
if (searchInput) {
searchInput.addEventListener('input', (e) => renderSearch(e.target.value));
}
document.querySelectorAll('.chip-btn').forEach((btn) => {
btn.addEventListener('click', () => {
searchInput.value = btn.dataset.query;
renderSearch(btn.dataset.query);
});
});
document.querySelectorAll('.tab-btn').forEach((btn) => {
btn.addEventListener('click', () => {
document.querySelectorAll('.tab-btn').forEach((b) => {
b.classList.remove('active');
b.setAttribute('aria-selected', 'false');
});
document.querySelectorAll('.tab-panel').forEach((p) => p.classList.remove('active'));
btn.classList.add('active');
btn.setAttribute('aria-selected', 'true');
const panel = document.getElementById('panel-' + btn.dataset.panel);
if (panel) panel.classList.add('active');
});
});
document.querySelectorAll('.copy-btn').forEach((btn) => {
btn.addEventListener('click', async () => {
const text = btn.dataset.copy || '';
const prev = btn.innerHTML;
try {
await navigator.clipboard.writeText(text);
btn.textContent = 'Copied!';
setTimeout(() => { btn.innerHTML = prev; }, 1500);
} catch {
btn.textContent = 'Select & Copy';
}
});
});
(async () => {
try {
const res = await fetch('https://api.github.com/repos/biezz-2/All-agent-route/commits?per_page=1');
if (!res.ok) return;
const data = await res.json();
if (Array.isArray(data) && data[0] && data[0].sha) {
const shortSha = data[0].sha.slice(0, 7);
const dateStr = data[0].commit?.committer?.date?.slice(0, 10) || '';
const el = document.getElementById('live-commit-label');
if (el) {
el.innerHTML = `Latest <code>main</code>: <strong>${shortSha}</strong>${dateStr ? ' (' + dateStr + ')' : ''} · OmniGate Rust + Upstream OAuth 2.0.`;
}
}
} catch {
}
})();