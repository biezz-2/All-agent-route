(function initV2Scroll() {
const progressBar = document.getElementById('v2-scroll-progress');
const gridSections = document.querySelectorAll('.blueprint-grid');
const stageEls = document.querySelectorAll('.lazy-stage');
const stageObserver = new IntersectionObserver((entries) => {
entries.forEach((entry) => {
if (entry.isIntersecting) {
entry.target.classList.add('is-visible');
stageObserver.unobserve(entry.target);
}
});
}, { threshold: 0.12, rootMargin: '0px 0px -40px 0px' });
stageEls.forEach((el) => stageObserver.observe(el));
let ticking = false;
window.addEventListener('scroll', () => {
if (ticking) return;
ticking = true;
requestAnimationFrame(() => {
const doc = document.documentElement;
const pct = (doc.scrollTop / (doc.scrollHeight - doc.clientHeight || 1)) * 100;
if (progressBar) progressBar.style.width = pct.toFixed(1) + '%';
const offset = (window.scrollY * 0.08).toFixed(1) + 'px';
gridSections.forEach((sec) => sec.style.setProperty('--grid-parallax', offset));
ticking = false;
});
}, { passive: true });
})();
function initHeroThree() {
if (window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches) return;
const canvas = document.getElementById('hero-three-canvas');
const hero = document.getElementById('hero-section');
if (!canvas || !hero || !window.THREE) return;
let renderer;
try {
renderer = new THREE.WebGLRenderer({ canvas, alpha: true, antialias: true, powerPreference: 'high-performance' });
} catch (e) {
return;
}
const scene = new THREE.Scene();
const width = hero.clientWidth || window.innerWidth;
const height = hero.clientHeight || 720;
const camera = new THREE.PerspectiveCamera(36, width / height, 0.1, 100);
camera.position.set(0.3, 1.55, 7.6);
camera.lookAt(0, 0.25, 0);
renderer.setPixelRatio(Math.min(window.devicePixelRatio || 1, 2));
renderer.setSize(width, height, false);
renderer.toneMapping = THREE.ACESFilmicToneMapping;
renderer.toneMappingExposure = 1.15;
scene.add(new THREE.HemisphereLight(0xffffff, 0x0a0a0a, 0.65));
const keyLight = new THREE.DirectionalLight(0xffffff, 2.2);
keyLight.position.set(5, 8, 6);
scene.add(keyLight);
const indigoRim = new THREE.PointLight(0x6798ff, 4.5, 16);
indigoRim.position.set(-3.5, 2.2, 2.5);
scene.add(indigoRim);
const screenGlow = new THREE.PointLight(0x6798ff, 2.2, 7);
screenGlow.position.set(0, 0.9, 1.1);
scene.add(screenGlow);
const stage = new THREE.Group();
stage.position.set(0, -0.35, 0);
scene.add(stage);
const chassisMat = new THREE.MeshStandardMaterial({ color: 0x1a1c20, metalness: 0.88, roughness: 0.28 });
const darkKeyMat = new THREE.MeshStandardMaterial({ color: 0x0e0f12, metalness: 0.25, roughness: 0.65 });
const activeKeyMat = new THREE.MeshStandardMaterial({ color: 0x6798ff, emissive: 0x6798ff, emissiveIntensity: 0.9, metalness: 0.2, roughness: 0.3 });
const deckMat = new THREE.MeshStandardMaterial({ color: 0x111215, metalness: 0.6, roughness: 0.45 });
const screenCanvas = document.createElement('canvas');
screenCanvas.width = 1024;
screenCanvas.height = 640;
const sctx = screenCanvas.getContext('2d');
const screenTex = new THREE.CanvasTexture(screenCanvas);
screenTex.anisotropy = 4;
const termLines = [
'$ claude mcp add --transport http omnigate',
'✓ Connected → https://omnigate.example.com/mcp',
'$ search_tools "github commit"',
'  [T0] github::get_file_contents  ACTIVE',
'  [T1] github::push_files         GRANTED',
'$ invoke_write github::push_files',
'  → SHA 226cb8a pushed to gh-pages',
'  → audit_logs written · secrets redacted'
];
function drawScreen(elapsed) {
sctx.fillStyle = '#08090c';
sctx.fillRect(0, 0, 1024, 640);
sctx.strokeStyle = 'rgba(103,152,255,0.06)';
sctx.lineWidth = 1;
for (let x = 0; x < 1024; x += 48) {
sctx.beginPath(); sctx.moveTo(x, 0); sctx.lineTo(x, 640); sctx.stroke();
}
for (let y = 0; y < 640; y += 48) {
sctx.beginPath(); sctx.moveTo(0, y); sctx.lineTo(1024, y); sctx.stroke();
}
sctx.fillStyle = '#141418';
sctx.fillRect(0, 0, 1024, 52);
sctx.fillStyle = '#6798ff';
sctx.beginPath(); sctx.arc(32, 26, 7, 0, Math.PI * 2); sctx.fill();
sctx.fillStyle = '#454545';
sctx.beginPath(); sctx.arc(56, 26, 7, 0, Math.PI * 2); sctx.fill();
sctx.beginPath(); sctx.arc(80, 26, 7, 0, Math.PI * 2); sctx.fill();
sctx.fillStyle = '#a7a7a7';
sctx.font = '500 18px "JetBrains Mono", monospace';
sctx.fillText('omnigate-gateway — rust/app', 112, 32);
const totalChars = termLines.join('\n').length;
const cycle = (elapsed * 26) % (totalChars + 55);
let remaining = Math.floor(cycle);
let y = 112;
sctx.font = '400 22px "JetBrains Mono", monospace';
for (let i = 0; i < termLines.length; i++) {
const line = termLines[i];
if (remaining <= 0) break;
const slice = line.slice(0, Math.min(line.length, remaining));
remaining -= line.length + 1;
if (line.startsWith('$')) sctx.fillStyle = '#ffffff';
else if (line.startsWith('✓') || line.includes('ACTIVE')) sctx.fillStyle = '#6798ff';
else sctx.fillStyle = '#a7a7a7';
sctx.fillText(slice, 48, y);
if (remaining <= 0 && Math.floor(elapsed * 2.5) % 2 === 0) {
const w = sctx.measureText(slice).width;
sctx.fillStyle = '#6798ff';
sctx.fillRect(48 + w + 4, y - 20, 12, 24);
}
y += 54;
}
screenTex.needsUpdate = true;
}
function createRoundedRectShape(w, h, r) {
const s = new THREE.Shape();
s.moveTo(-w/2 + r, -h/2);
s.lineTo(w/2 - r, -h/2);
s.quadraticCurveTo(w/2, -h/2, w/2, -h/2 + r);
s.lineTo(w/2, h/2 - r);
s.quadraticCurveTo(w/2, h/2, w/2 - r, h/2);
s.lineTo(-w/2 + r, h/2);
s.quadraticCurveTo(-w/2, h/2, -w/2, h/2 - r);
s.lineTo(-w/2, -h/2 + r);
s.quadraticCurveTo(-w/2, -h/2, -w/2 + r, -h/2);
return s;
}
const laptop = new THREE.Group();
laptop.position.set(0, -0.1, 0.2);
stage.add(laptop);
const baseGeo = new THREE.ExtrudeGeometry(createRoundedRectShape(3.5, 2.25, 0.14), {
depth: 0.08,
bevelEnabled: true,
bevelThickness: 0.025,
bevelSize: 0.025,
bevelSegments: 5,
curveSegments: 16
});
baseGeo.rotateX(Math.PI / 2);
const baseMesh = new THREE.Mesh(baseGeo, chassisMat);
laptop.add(baseMesh);
const padGeo = new THREE.BoxGeometry(1.1, 0.012, 0.68);
const padMesh = new THREE.Mesh(padGeo, deckMat);
padMesh.position.set(0, 0.028, 0.62);
laptop.add(padMesh);
const keys = [];
const keyGeo = new THREE.BoxGeometry(0.19, 0.028, 0.15);
for (let row = 0; row < 5; row++) {
for (let col = 0; col < 12; col++) {
const mat = darkKeyMat.clone();
const k = new THREE.Mesh(keyGeo, mat);
const x = -1.27 + col * 0.231;
const z = -0.68 + row * 0.195;
k.position.set(x, 0.038, z);
laptop.add(k);
keys.push({ mesh: k, baseY: 0.038, row, col });
}
}
const hinge = new THREE.Group();
hinge.position.set(0, 0.04, -1.06);
hinge.rotation.x = -0.26; // Open 105°
laptop.add(hinge);
const lidGeo = new THREE.ExtrudeGeometry(createRoundedRectShape(3.5, 2.22, 0.12), {
depth: 0.06,
bevelEnabled: true,
bevelThickness: 0.02,
bevelSize: 0.02,
bevelSegments: 5,
curveSegments: 16
});
const lidMesh = new THREE.Mesh(lidGeo, chassisMat);
lidMesh.position.set(0, 1.12, -0.06);
hinge.add(lidMesh);
const screenPlane = new THREE.Mesh(
new THREE.PlaneGeometry(3.26, 2.02),
new THREE.MeshBasicMaterial({ map: screenTex })
);
screenPlane.position.set(0, 1.12, 0.026);
hinge.add(screenPlane);
const pCount = 240;
const pPos = new Float32Array(pCount * 3);
for (let i = 0; i < pCount; i++) {
const angle = (i / pCount) * Math.PI * 2;
const r = 3.6 + (Math.random() - 0.5) * 0.65;
pPos[i * 3] = Math.cos(angle) * r;
pPos[i * 3 + 1] = 0.8 + Math.sin(angle * 3) * 0.35 + (Math.random() - 0.5) * 0.3;
pPos[i * 3 + 2] = Math.sin(angle) * (r * 0.45) - 1.2;
}
const pGeo = new THREE.BufferGeometry();
pGeo.setAttribute('position', new THREE.BufferAttribute(pPos, 3));
const pRing = new THREE.Points(
pGeo,
new THREE.PointsMaterial({ color: 0x6798ff, size: 0.036, transparent: true, opacity: 0.42 })
);
stage.add(pRing);
let targetX = -0.18, targetY = 0.08;
window.addEventListener('pointermove', (e) => {
targetX = ((e.clientX / window.innerWidth) - 0.5) * 0.45;
targetY = ((e.clientY / window.innerHeight) - 0.5) * 0.22;
}, { passive: true });
const onResize = () => {
const w = hero.clientWidth || window.innerWidth;
const h = hero.clientHeight || 720;
camera.aspect = w / h;
camera.updateProjectionMatrix();
renderer.setSize(w, h, false);
};
window.addEventListener('resize', onResize, { passive: true });
const clock = new THREE.Clock();
let lastKeyIdx = -1;
let nextKeyAt = 0;
function animate() {
requestAnimationFrame(animate);
const t = clock.getElapsedTime();
const scrollF = Math.min(window.scrollY / 900, 1);
drawScreen(t);
if (t > nextKeyAt) {
lastKeyIdx = Math.floor(Math.random() * keys.length);
nextKeyAt = t + 0.09 + Math.random() * 0.11;
}
keys.forEach((k, idx) => {
const isActive = idx === lastKeyIdx;
const targetYKey = isActive ? k.baseY - 0.018 : k.baseY;
k.mesh.position.y += (targetYKey - k.mesh.position.y) * 0.35;
k.mesh.material.emissive.setHex(isActive ? 0x6798ff : 0x000000);
k.mesh.material.emissiveIntensity = isActive ? 0.85 : 0;
});
pRing.rotation.y = t * 0.08;
stage.rotation.y += (targetX - stage.rotation.y) * 0.045;
stage.rotation.x += (targetY - stage.rotation.x) * 0.045;
stage.position.y = -0.35 + Math.sin(t * 0.9) * 0.04 - scrollF * 0.6;
renderer.render(scene, camera);
}
animate();
}
if (document.readyState === 'complete') {
initHeroThree();
} else {
window.addEventListener('load', initHeroThree);
}