// Injected only by the temporary debug desktop preflight after the main page loads.
(() => {
  const api = window.__TAURI_INTERNALS__;
  const image = new Image();
  let reported = false;
  const timer = setTimeout(() => finish(false, 'asset load timed out'), 15000);
  function finish(loaded, error) {
    if (reported) return;
    reported = true;
    clearTimeout(timer);
    const report = {
      loaded,
      error,
      width: image.naturalWidth,
      height: image.naturalHeight,
      url: image.src,
      userAgent: navigator.userAgent,
      platform: navigator.platform,
    };
    api.invoke('frontend_log', {
      level: loaded ? 'info' : 'error',
      message: `RAPIDRAW_STORAGE_PROBE_ASSET ${JSON.stringify(report)}`,
    }).catch((failure) => console.error('Storage preflight report failed', failure));
  }
  image.onload = () => finish(image.naturalWidth === 32 && image.naturalHeight === 24, null);
  image.onerror = () => finish(false, 'asset failed to load');
  image.src = api.convertFileSrc(__RAPIDRAW_STORAGE_PROBE_PATH__, 'asset');
  const started = performance.now();
  const cards = () => [...document.querySelectorAll('[data-bench-id="thumbnail"]')];
  const coverage = () => cards().map((card) => ({
    text: card.textContent?.slice(0, 180),
    visible: card.getBoundingClientRect().width > 0 && card.getBoundingClientRect().height > 0,
    images: [...card.querySelectorAll('img')].map((img) => ({
      loaded: img.complete && img.naturalWidth > 0,
      width: img.naturalWidth,
      height: img.naturalHeight,
      src: img.src,
    })),
  }));
  const observe = setInterval(() => {
    const thumbnails = coverage();
    if (thumbnails.length >= 2 && thumbnails.every((card) => card.images.some((img) => img.loaded))) {
      clearInterval(observe);
      api.invoke('frontend_log', {
        level: 'info',
        message: `RAPIDRAW_STORAGE_PROBE_LIBRARY ${JSON.stringify({ thumbnails, body: document.body.innerText.slice(0, 1500) })}`,
      }).catch(console.error);
    } else if (performance.now() - started > 90000) {
      clearInterval(observe);
      api.invoke('frontend_log', {
        level: 'warn',
        message: `RAPIDRAW_STORAGE_PROBE_LIBRARY ${JSON.stringify({ timeout: true, thumbnails, body: document.body.innerText.slice(0, 1500) })}`,
      }).catch(console.error);
    }
  }, 250);
})();
