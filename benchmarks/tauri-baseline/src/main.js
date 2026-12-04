let benchmarkReady=false;
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWebviewWindow } from '@tauri-apps/api/webviewWindow';
import { open } from '@tauri-apps/plugin-dialog';

const state = {
  media_kind: 'builtin',
  builtin_theme: 'glacier',
  media_path: null,
  fps: 24,
  brightness: 88,
  pushing: true,
  swap_rb: false,
  show_cpu_temp: true,
  show_cpu_usage: true,
  show_cpu_power: false,
  show_cpu_freq: false,
  show_gpu_temp: true,
  show_gpu_usage: false,
  show_gpu_power: false,
  show_gpu_freq: false,
  show_ram_usage: false,
  show_clock: true,
  screen_orientations: {},
  screen_media: {},
};

let lastTelemetry = {
  cpu_usage: 0,
  cpu_temp: null,
  cpu_power_w: null,
  cpu_freq_ghz: null,
  cpu_temp_note: null,
  gpu_temp: null,
  gpu_usage: null,
  gpu_power_w: null,
  gpu_freq_mhz: null,
  ram_usage: 0,
  clock: '--:--',
  clock_sec: '--:--:--',
  hour: 10,
  minute: 10,
  second: 30,
  date_str: '---',
};
let lastDevice = { connected: false, device_name: 'USB LCD', resolution: '--', targets: [], error: null };
let selectedTargetId = '';
let lastViews = [];
let viewFingerprint = '';
let targetFingerprint = '';
let syncTimer = null;
let syncSeq = 0;

// Elements
const syncStatus = document.getElementById('sync-status');
const syncText = document.getElementById('sync-text');
const devLed = document.getElementById('dev-led');
const devText = document.getElementById('dev-text');
const stageMeta = document.getElementById('stage-meta');
const cacheMeta = document.getElementById('cache-meta');

const lcdScreen = document.getElementById('lcd-screen');
const targetSelect = document.getElementById('screen-select');
const orientationSelect = document.getElementById('orientation-select');
const orientationHint = document.getElementById('orientation-hint');
const resolutionChip = document.getElementById('resolution-chip');
const previewArea = document.getElementById('preview-area');
const bezel = document.getElementById('lcd-bezel');
const previewEmpty = document.getElementById('preview-empty');
const previewCanvas = document.getElementById('preview-canvas');
const previewCtx = previewCanvas.getContext('2d', { alpha: false });

const brightnessRange = document.getElementById('brightness-range');
const brightnessVal = document.getElementById('brightness-val');
const pushToggle = document.getElementById('push-toggle');
const pushStateLabel = document.getElementById('push-state-label');

const dropzone = document.getElementById('dropzone');
const kindChip = document.getElementById('kind-chip');
const fileLabel = document.getElementById('file-label');
const mediaTargetLabel = document.getElementById('media-target-label');
const adminBtn = document.getElementById('admin-btn');

const valClock = document.getElementById('val-clock');
const valCpuUsage = document.getElementById('val-cpu-usage');
const valCpuTemp = document.getElementById('val-cpu-temp');
const valCpuPower = document.getElementById('val-cpu-power');
const valCpuFreq = document.getElementById('val-cpu-freq');
const valGpuTemp = document.getElementById('val-gpu-temp');
const valGpuUsage = document.getElementById('val-gpu-usage');
const valGpuPower = document.getElementById('val-gpu-power');
const valGpuFreq = document.getElementById('val-gpu-freq');
const valRamUsage = document.getElementById('val-ram-usage');

const swClock = document.getElementById('sw-clock');
const swCpuUsage = document.getElementById('sw-cpu-usage');
const swCpuTemp = document.getElementById('sw-cpu-temp');
const swCpuPower = document.getElementById('sw-cpu-power');
const swCpuFreq = document.getElementById('sw-cpu-freq');
const swGpuTemp = document.getElementById('sw-gpu-temp');
const swGpuUsage = document.getElementById('sw-gpu-usage');
const swGpuPower = document.getElementById('sw-gpu-power');
const swGpuFreq = document.getElementById('sw-gpu-freq');
const swRamUsage = document.getElementById('sw-ram-usage');
const swSwapRb = document.getElementById('sw-swap-rb');

function detectKindByExt(path) {
  const ext = (path.split('.').pop() || '').toLowerCase();
  if (ext === 'gif') return 'gif';
  if (['png', 'jpg', 'jpeg', 'webp', 'bmp'].includes(ext)) return 'image';
  return 'video';
}

function setSyncState(mode, msg) {
  syncStatus.className = `sync-status ${mode}`;
  syncText.textContent = msg;
}

let currentUiScale = 1;

function updateViewportScale() {
  const vw = window.innerWidth;
  const vh = window.innerHeight;
  // Default window (960x640) stays 1.0x; maximized 1080p/2K/4K smoothly scales up with vector sharpness
  const target = Math.min(vw / 1160, vh / 700);
  const scale = target > 1.05 ? Math.min(3.2, Math.round(target * 100) / 100) : 1;
  if (scale !== currentUiScale) {
    currentUiScale = scale;
    document.documentElement.style.setProperty('--ui-scale', String(scale));
  }
  fitPreview();
}

let previewRafId = null;
let previewLastDrawMs = 0;
let previewActiveFps = 0;
let previewInFlight = false;
let lastCachedFrames = -1;

function stopVideoPreviewLoop() {
  if (previewRafId !== null) {
    cancelAnimationFrame(previewRafId);
    previewRafId = null;
  }
  previewActiveFps = 0;
}

function activeTarget() {
  return (lastDevice.targets || []).find(target => target.id === selectedTargetId);
}

function activeMedia(targetId = selectedTargetId) {
  return state.screen_media?.[targetId] || {
    media_kind: state.media_kind,
    builtin_theme: state.builtin_theme,
    media_path: state.media_path,
  };
}

function setScreenMedia(changes, targetId = selectedTargetId) {
  if (!targetId) {
    setSyncState('error', '请先连接并选择屏幕');
    return false;
  }
  state.screen_media = { ...(state.screen_media || {}), [targetId]: { ...activeMedia(targetId), ...changes } };
  return true;
}

function renderMediaUi() {
  const target = activeTarget();
  const media = activeMedia();
  mediaTargetLabel.textContent = target ? `${target.name} · 独立设置` : '请先连接并选择屏幕';
  document.querySelectorAll('#theme-grid .theme-btn').forEach(btn => {
    btn.disabled = !target;
    btn.classList.toggle('active', media.media_kind === 'builtin' && btn.dataset.theme === media.builtin_theme);
  });
  dropzone.classList.toggle('disabled', !target);
  dropzone.setAttribute('aria-disabled', String(!target));
  kindChip.textContent = media.media_kind.toUpperCase();
  if (media.media_kind === 'builtin' || !media.media_path) fileLabel.textContent = '拖入或选择 MP4 / GIF / PNG / JPG';
  else fileLabel.textContent = media.media_path.split(/[/\\]/).pop() || media.media_path;
  fileLabel.title = media.media_path || '仅应用到当前选择的屏幕';
}

function activeView() {
  return lastViews.find(view => view.id === selectedTargetId) || activeTarget();
}

function updateViewUi() {
  const target = activeTarget();
  const view = activeView();
  orientationSelect.disabled = !target;
  orientationSelect.value = state.screen_orientations?.[selectedTargetId] || 'auto';
  resolutionChip.textContent = view ? `${view.width}×${view.height}` : '待识别';
  resolutionChip.title = target ? `屏幕原生尺寸 ${target.width}×${target.height}，输出旋转 ${view.rotation || 0}°` : '';
  orientationHint.textContent = target ? `原生 ${target.width}×${target.height}` : '等待连接';
  const fingerprint = JSON.stringify(view || null);
  if (fingerprint !== viewFingerprint) {
    viewFingerprint = fingerprint;
    previewCanvas.style.display = 'none';
    previewEmpty.hidden = false;
    fitPreview();
    fetchSinglePreviewFrame();
  }
}

function fitPreview() {
  const target = activeView();
  if (!target) return;
  const scale = Math.min((previewArea.clientWidth - 20) / target.width,
    (previewArea.clientHeight - 20) / target.height);
  if (scale <= 0) return;
  bezel.style.width = `${Math.floor(target.width * scale)}px`;
  bezel.style.height = `${Math.floor(target.height * scale)}px`;
}

async function fetchSinglePreviewFrame() {
  if (previewInFlight || !selectedTargetId || !lastDevice.connected) return;
  const targetId = selectedTargetId;
  previewInFlight = true;
  try {
    const buf = await invoke('get_preview_frame', { targetId });
    if (targetId !== selectedTargetId || !buf || buf.byteLength < 8) return;
    const header = new DataView(buf);
    const width = header.getUint32(0, true);
    const height = header.getUint32(4, true);
    if (!width || !height || width > 640 || height > 640 || buf.byteLength !== 8 + width * height * 4) return;
    const view = activeView();
    if (view && Math.abs(width / height - view.width / view.height) > 0.01) return;
    if (previewCanvas.width !== width || previewCanvas.height !== height) {
      previewCanvas.width = width;
      previewCanvas.height = height;
    }
    previewCtx.putImageData(new ImageData(new Uint8ClampedArray(buf, 8), width, height), 0, 0);
    previewEmpty.hidden = true;
    previewCanvas.style.display = 'block';
    if (!benchmarkReady) { benchmarkReady=true; requestAnimationFrame(()=>invoke('benchmark_ready')); }
  } catch (_) {
    // A reconnect or media decode can briefly leave this target without a frame.
  } finally {
    previewInFlight = false;
  }
}

function previewRafTick(now) {
  previewRafId = null;
  if (now - previewLastDrawMs >= 1000 / previewActiveFps - 1.5) {
    previewLastDrawMs = now;
    fetchSinglePreviewFrame();
  }
  if (previewActiveFps > 0) previewRafId = requestAnimationFrame(previewRafTick);
}

function syncPreviewLoopState() {
  const media = activeMedia();
  const animated = (media.media_kind === 'video' || media.media_kind === 'gif') && state.pushing && state.fps > 0;
  const fps = animated ? Math.min(15, state.fps) : 2;
  if (lastDevice.connected && document.visibilityState === 'visible' && document.hasFocus()) {
    if (previewActiveFps !== fps || previewRafId === null) {
      stopVideoPreviewLoop();
      previewActiveFps = fps;
      previewLastDrawMs = 0;
      previewRafId = requestAnimationFrame(previewRafTick);
    }
  } else stopVideoPreviewLoop();
}

function updatePreviewMedia() {
  // All themes, HUDs and media come from the same native framebuffer as USB.
  lcdScreen.style.filter = '';
  fetchSinglePreviewFrame();
  syncPreviewLoopState();
}

function setLiveVal(el, text, ok) {
  el.textContent = text;
  el.className = ok ? 'live-val' : 'live-val muted';
}

function renderTelemetry(t) {
  lastTelemetry = t;
  valClock.textContent = t.clock || '--:--';
  valCpuUsage.textContent = `${t.cpu_usage}%`;
  valRamUsage.textContent = `${t.ram_usage ?? 0}%`;

  if (t.cpu_temp != null) {
    setLiveVal(valCpuTemp, `${t.cpu_temp}°C`, true);
    adminBtn.style.display = 'none';
  } else {
    setLiveVal(valCpuTemp, '--°C', false);
    if (t.cpu_temp_action === 'install_pawnio') {
      adminBtn.textContent = '装驱动';
      adminBtn.title = '一键安装内置的微软签名 PawnIO 驱动以直读 CPU 温度与功耗';
      adminBtn.dataset.action = 'install_pawnio';
      adminBtn.style.display = 'inline-block';
    } else if (t.cpu_temp_action === 'relaunch_admin') {
      adminBtn.textContent = '提权';
      adminBtn.title = '以管理员身份重启以读取 CPU 温度与功耗传感器';
      adminBtn.dataset.action = 'relaunch_admin';
      adminBtn.style.display = 'inline-block';
    } else {
      adminBtn.style.display = 'none';
    }
  }

  setLiveVal(valCpuPower, t.cpu_power_w != null ? `${t.cpu_power_w}W` : '--W', t.cpu_power_w != null);
  setLiveVal(valCpuFreq, t.cpu_freq_ghz != null ? `${t.cpu_freq_ghz.toFixed(2)}G` : '--G', t.cpu_freq_ghz != null);
  setLiveVal(valGpuTemp, t.gpu_temp != null ? `${t.gpu_temp}°C` : '--°C', t.gpu_temp != null);
  setLiveVal(valGpuUsage, t.gpu_usage != null ? `${t.gpu_usage}%` : '--%', t.gpu_usage != null);
  setLiveVal(valGpuPower, t.gpu_power_w != null ? `${t.gpu_power_w}W` : '--W', t.gpu_power_w != null);
  setLiveVal(valGpuFreq, t.gpu_freq_mhz != null ? `${t.gpu_freq_mhz}M` : '--M', t.gpu_freq_mhz != null);

}

function renderDevice(dev) {
  lastDevice = dev;
  const targets = dev.targets || [];
  const fingerprint = JSON.stringify(targets);
  if (fingerprint !== targetFingerprint) {
    targetFingerprint = fingerprint;
    if (!targets.some(target => target.id === selectedTargetId)) selectedTargetId = targets[0]?.id || '';
    targetSelect.replaceChildren();
    for (const target of targets) {
      const option = document.createElement('option');
      option.value = target.id;
      option.textContent = `${target.name} · 原生 ${target.width}×${target.height}`;
      targetSelect.appendChild(option);
    }
    if (!targets.length) {
      const option = document.createElement('option');
      option.textContent = '等待连接屏幕';
      targetSelect.appendChild(option);
    }
    targetSelect.disabled = !targets.length;
    targetSelect.value = selectedTargetId;
    previewCanvas.style.display = 'none';
    previewEmpty.hidden = false;
    previewEmpty.textContent = targets.length ? '正在生成原生预览…' : '等待连接屏幕';
    fitPreview();
    fetchSinglePreviewFrame();
  }
  updateViewUi();
  renderMediaUi();
  if (dev.connected) {
    devLed.className = dev.error ? 'dev-led off' : 'dev-led on';
    devText.textContent = dev.error ? `输出异常：${dev.error}` : `${dev.device_name} 已连接`;
    const media = activeMedia();
    const isStatic = state.fps === 0 || media.media_kind === 'builtin' || media.media_kind === 'image';
    stageMeta.textContent = dev.error ? 'ERROR' : !state.pushing ? '已暂停' : isStatic ? 'STATIC' : `${state.fps} FPS`;
  } else {
    devLed.className = 'dev-led off';
    devText.textContent = dev.error ? `未连接 (${dev.error})` : '未连接';
    stageMeta.textContent = 'OFFLINE';
  }
  syncPreviewLoopState();
}

orientationSelect.addEventListener('change', () => {
  if (!selectedTargetId) return;
  state.screen_orientations = { ...(state.screen_orientations || {}), [selectedTargetId]: orientationSelect.value };
  scheduleApply(0, '正在调整屏幕方向…');
});

targetSelect.addEventListener('change', () => {
  selectedTargetId = targetSelect.value;
  renderMediaUi();
  updateViewUi();
  renderDevice(lastDevice);
  previewCanvas.style.display = 'none';
  previewEmpty.hidden = false;
  fitPreview();
  fetchSinglePreviewFrame();
});

function syncUi() {
  brightnessRange.value = state.brightness;
  brightnessVal.textContent = `${state.brightness}%`;
  pushToggle.checked = state.pushing;
  pushStateLabel.textContent = state.pushing ? '推流中' : '已暂停';

  swClock.checked = state.show_clock;
  swCpuUsage.checked = state.show_cpu_usage;
  swCpuTemp.checked = state.show_cpu_temp;
  swCpuPower.checked = Boolean(state.show_cpu_power);
  swCpuFreq.checked = Boolean(state.show_cpu_freq);
  swGpuTemp.checked = state.show_gpu_temp;
  swGpuUsage.checked = state.show_gpu_usage;
  swGpuPower.checked = Boolean(state.show_gpu_power);
  swGpuFreq.checked = Boolean(state.show_gpu_freq);
  swRamUsage.checked = Boolean(state.show_ram_usage);
  swSwapRb.checked = state.swap_rb;

  document.querySelectorAll('#fps-seg .seg-btn').forEach((btn) => {
    btn.classList.toggle('active', Number(btn.dataset.fps) === state.fps);
  });

  renderMediaUi();

  updatePreviewMedia();
  renderTelemetry(lastTelemetry);
  renderDevice(lastDevice);
}

/**
 * Push config to Rust backend with explicit in-flight state & debounce support.
 */
function scheduleApply(delayMs = 0, busyMsg = '同步中...') {
  if (syncTimer) clearTimeout(syncTimer);
  const mySeq = ++syncSeq;
  syncTimer = setTimeout(async () => {
    setSyncState('busy', busyMsg);
    try {
      const snap = await invoke('apply_config', { newConfig: structuredClone(state) });
      if (mySeq !== syncSeq) return;
      Object.assign(state, snap.config);
      lastViews = snap.views || [];
      lastCachedFrames = snap.cached_frames;
      cacheMeta.textContent = `缓存 ${snap.cached_frames} 帧`;
      renderTelemetry(snap.telemetry);
      renderDevice(snap.device);
      renderMediaUi();
      fetchSinglePreviewFrame();
      syncPreviewLoopState();
      setSyncState('', '已同步');
    } catch (err) {
      if (mySeq !== syncSeq) return;
      setSyncState('error', `失败: ${err}`);
    }
  }, delayMs);
}

function selectLocalFile(path, targetId = selectedTargetId) {
  const kind = detectKindByExt(path);
  if (!setScreenMedia({ media_path: path, media_kind: kind }, targetId)) return;
  syncUi();
  const msg = kind === 'video' ? '正在解码当前屏幕的视频…' : '正在加载当前屏幕的媒体…';
  scheduleApply(0, msg);
}

// Theme choices apply only to the selected display.
document.querySelectorAll('#theme-grid .theme-btn').forEach(btn => {
  btn.addEventListener('click', () => {
    if (!setScreenMedia({media_kind:'builtin',media_path:null,builtin_theme:btn.dataset.theme})) return;
    syncUi();
    scheduleApply(0, '正在切换当前屏幕主题…');
  });
});

// FPS pills
document.querySelectorAll('#fps-seg .seg-btn').forEach((btn) => {
  btn.addEventListener('click', () => {
    state.fps = Number(btn.dataset.fps);
    syncUi();
    const msg = activeMedia().media_kind === 'video' ? '正在重新采样帧率...' : '同步中...';
    scheduleApply(0, msg);
  });
});

// Brightness slider (instant preview + 120ms debounced USB push)
brightnessRange.addEventListener('input', () => {
  state.brightness = Number(brightnessRange.value);
  brightnessVal.textContent = `${state.brightness}%`;
  lcdScreen.style.filter = '';
  scheduleApply(120, '同步亮度...');
});

// Push live toggle
pushToggle.addEventListener('change', () => {
  state.pushing = pushToggle.checked;
  pushStateLabel.textContent = state.pushing ? '推流中' : '已暂停';
  renderDevice(lastDevice);
  syncPreviewLoopState();
  scheduleApply(0, state.pushing ? '恢复推流...' : '暂停推流...');
});

// Telemetry toggles (instant preview + instant push)
[
  [swClock, 'show_clock'],
  [swCpuUsage, 'show_cpu_usage'],
  [swCpuTemp, 'show_cpu_temp'],
  [swCpuPower, 'show_cpu_power'],
  [swCpuFreq, 'show_cpu_freq'],
  [swGpuTemp, 'show_gpu_temp'],
  [swGpuUsage, 'show_gpu_usage'],
  [swGpuPower, 'show_gpu_power'],
  [swGpuFreq, 'show_gpu_freq'],
  [swRamUsage, 'show_ram_usage'],
  [swSwapRb, 'swap_rb'],
].forEach(([el, key]) => {
  el.addEventListener('change', () => {
    state[key] = el.checked;
    renderTelemetry(lastTelemetry);
    scheduleApply(0, '同步叠加项...');
  });
});

// File picker
dropzone.addEventListener('click', async () => {
  const targetId = selectedTargetId;
  if (!targetId) return;
  const selected = await open({
    multiple: false,
    filters: [
      {
        name: 'Media (Video / GIF / Image)',
        extensions: ['mp4', 'mov', 'mkv', 'webm', 'avi', 'gif', 'png', 'jpg', 'jpeg', 'webp', 'bmp'],
      },
    ],
  });
  if (typeof selected === 'string') {
    selectLocalFile(selected, targetId);
  }
});

// Install PawnIO driver or elevate to read CPU Temp
adminBtn.addEventListener('click', async () => {
  const action = adminBtn.dataset.action || 'relaunch_admin';
  if (action === 'install_pawnio') {
    setSyncState('busy', '正在启动内置 PawnIO 驱动安装...');
    try {
      await invoke('install_pawnio');
      setSyncState('', '安装完成后温度将自动显示');
    } catch (err) {
      setSyncState('error', `${err}`);
    }
  } else {
    setSyncState('busy', '请求管理员授权...');
    try {
      await invoke('relaunch_admin');
    } catch (err) {
      setSyncState('error', `${err}`);
    }
  }
});

// Native Tauri drag-and-drop
try {
  const appWin = getCurrentWebviewWindow();
  appWin.onDragDropEvent((event) => {
    if (event.payload.type === 'enter' || event.payload.type === 'over') {
      dropzone.classList.add('dragover');
    } else if (event.payload.type === 'leave') {
      dropzone.classList.remove('dragover');
    } else if (event.payload.type === 'drop') {
      dropzone.classList.remove('dragover');
      const paths = event.payload.paths;
      if (paths && paths.length > 0) {
        selectLocalFile(paths[0]);
      }
    }
  });
} catch (_) {}

// Redraw builtin canvas crisply on resize & smoothly scale maximized/4K viewports
window.addEventListener('resize', updateViewportScale);
window.addEventListener('focus', syncPreviewLoopState);
window.addEventListener('blur', syncPreviewLoopState);
document.addEventListener('visibilitychange', syncPreviewLoopState);
new ResizeObserver(fitPreview).observe(previewArea);
updateViewportScale();

async function poll() {
  try {
    const snap = await invoke('get_state');
    lastViews = snap.views || [];
    const framesChanged = snap.cached_frames !== lastCachedFrames;
    lastCachedFrames = snap.cached_frames;
    cacheMeta.textContent = `缓存 ${snap.cached_frames} 帧`;
    renderTelemetry(snap.telemetry);
    renderDevice(snap.device);
    if (document.visibilityState === 'visible' || framesChanged) {
      fetchSinglePreviewFrame();
    }
  } catch (_) {}
}

(async () => {
  try {
    const snap = await invoke('get_state');
    Object.assign(state, snap.config);
    lastViews = snap.views || [];
    cacheMeta.textContent = `缓存 ${snap.cached_frames} 帧`;
    lastTelemetry = snap.telemetry;
    lastDevice = snap.device;
    syncUi();
  } catch (_) {
    syncUi();
  }
  setInterval(poll, 1000);
})();
