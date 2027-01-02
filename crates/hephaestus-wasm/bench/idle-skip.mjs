// Check the two things `WindowApp::needs_redraw` promises on the WebGL2 host.
//
//   1. The skip engages. Rendering an unchanged model at an unchanged size
//      must produce no GL work at all — counted by wrapping the canvas's
//      `getContext` before the module loads, so every `drawArrays` /
//      `drawElements` / `clear` the renderer makes is visible to the page.
//   2. The skipped frame survives. The context is created without
//      `preserveDrawingBuffer`, so the drawing buffer is undefined once
//      composited and what stays on screen is the compositor's snapshot of
//      the canvas. Forcing recomposites of the canvas element — opacity and
//      transform toggles, each followed by a painted frame — must not blank
//      it, or an idle page would lose its plot the first time anything else
//      on the screen moved.
//
// Plus the recovery case: a resize after skipped frames must still draw.
//
//   node bench/idle-skip.mjs [--port 8093]
//
// Drives `bench/swap.html` for the same reason `swap.mjs` does — nothing on
// the page but the plot, so a screenshot's size classifies it. Expects the
// same fixtures: `www/document.hep`, `www/document.png`, and a built `dist/`.

import { createHash } from 'node:crypto';

import { launch, poll, serve } from './cdp.mjs';

const args = process.argv.slice(2);
const value = (name, fallback) => {
  const i = args.indexOf(`--${name}`);
  return i === -1 ? fallback : args[i + 1];
};
const PORT = Number(value('port', 8093));

const server = await serve(PORT);
let failures = 0;
const check = (ok, label, detail = '') => {
  console.log(`${ok ? 'ok  ' : 'FAIL'}  ${label}${detail ? `  ${detail}` : ''}`);
  if (!ok) failures += 1;
};

// Installed before any page script runs: count the GL entry points a present
// goes through, per context. Methods are bound to the raw context when read
// through the proxy, so the renderer sees no behavioural difference — only
// the counted names take a detour.
const GL_COUNTER = `
  window.__gl = { draws: 0, clears: 0 };
  const counted = new Set(['drawArrays', 'drawElements', 'drawElementsInstanced', 'drawArraysInstanced']);
  const original = HTMLCanvasElement.prototype.getContext;
  HTMLCanvasElement.prototype.getContext = function (kind, attrs) {
    const ctx = original.call(this, kind, attrs);
    if (!ctx || kind !== 'webgl2') return ctx;
    return new Proxy(ctx, {
      get(target, prop) {
        const v = target[prop];
        if (typeof v !== 'function') return v;
        if (counted.has(prop)) {
          return (...a) => { window.__gl.draws += 1; return v.apply(target, a); };
        }
        if (prop === 'clear') {
          return (...a) => { window.__gl.clears += 1; return v.apply(target, a); };
        }
        return v.bind(target);
      },
    });
  };
`;

const evaluate = async (call, expression) => {
  const { result, exceptionDetails } = await call('Runtime.evaluate', {
    expression,
    returnByValue: true,
    awaitPromise: true,
  });
  if (exceptionDetails) throw new Error(`page eval failed: ${exceptionDetails.text}`);
  return result.value;
};

// One composited frame's worth of size, as a blankness classifier: a page
// carrying the plot encodes several times larger than a cleared canvas over
// a white page, the same heuristic `swap.mjs` uses on screencast frames.
async function screenshot(call) {
  const { data } = await call('Page.captureScreenshot', { format: 'png' });
  const bytes = Buffer.from(data, 'base64');
  return { size: bytes.length, hash: createHash('sha1').update(bytes).digest('hex').slice(0, 12) };
}

// Force the canvas element to recomposite `n` times without any render call,
// waiting for a painted frame between toggles. Opacity below 1 and a 3D
// transform both make the compositor re-resolve the canvas's layer from its
// snapshot — the path that reads the undefined buffer, if anything does.
async function churn(call, n) {
  await evaluate(
    call,
    `(async () => {
       const canvas = document.getElementById('plot');
       const raf = () => new Promise((r) => requestAnimationFrame(() => requestAnimationFrame(r)));
       for (let i = 0; i < ${n}; i++) {
         canvas.style.opacity = '0.99';
         canvas.style.transform = 'translateZ(0)';
         await raf();
         canvas.style.opacity = '1';
         canvas.style.transform = '';
         await raf();
       }
       return 1;
     })()`,
  );
}

const session = await launch();
try {
  await session.call('Runtime.enable');
  await session.call('Page.enable');
  await session.call('Page.addScriptToEvaluateOnNewDocument', { source: GL_COUNTER });
  await session.call('Page.navigate', { url: `http://127.0.0.1:${PORT}/bench/swap.html` });
  await poll(
    session.call,
    `document.getElementById('frame') && 'ready' in document.getElementById('frame').dataset ? 1 : null`,
  );
  // Let the reveal settle: the swap retires the overlay in the same task, but
  // the compositor's own bookkeeping is not synchronous with the page's.
  await new Promise((r) => setTimeout(r, 300));

  const baseline = await screenshot(session.call);
  console.log(`\nbaseline frame   ${baseline.size} bytes  ${baseline.hash}`);

  // ---- 1. the skip engages: renders of an unchanged model make no GL calls.
  const before = await evaluate(session.call, 'window.__gl.draws');
  const skipped = await evaluate(
    session.call,
    `(() => {
       for (let i = 0; i < 3; i++) window.__view.handle.render();
       return window.__gl.draws;
     })()`,
  );
  check(
    skipped === before,
    'rendering an unchanged model draws nothing (the skip engages)',
    `${before} draw(s) before, ${skipped} after 3 render calls`,
  );

  // ---- 2. recomposites without a render leave the plot on screen.
  await churn(session.call, 10);
  const afterChurn = await screenshot(session.call);
  console.log(`after 10 recomposites   ${afterChurn.size} bytes  ${afterChurn.hash}`);
  check(
    afterChurn.size > baseline.size / 2,
    'the skipped frame survives recompositing without preserveDrawingBuffer',
    `${afterChurn.size} vs baseline ${baseline.size} bytes`,
  );

  // ---- 3. a resize after skipped frames still draws.
  const beforeResize = await evaluate(session.call, 'window.__gl.draws');
  await evaluate(
    session.call,
    `(() => {
       document.getElementById('frame').style.width = '850px';
       return 1;
     })()`,
  );
  // The ResizeObserver callback renders synchronously, but the observation
  // itself is delivered asynchronously — poll rather than sleeping.
  await poll(session.call, `window.__gl.draws > ${beforeResize} ? 1 : null`, { timeoutMs: 10000 });
  const afterResize = await screenshot(session.call);
  check(
    afterResize.size > baseline.size / 2,
    'a resize after skipped frames still draws',
    `${afterResize.size} bytes`,
  );

  if (session.consoleLines.length) {
    console.log('\npage console:');
    for (const line of session.consoleLines) console.log(`  ${line}`);
  }
} finally {
  session.done();
  server.kill();
}

console.log(failures ? `\n${failures} check(s) failed` : '\nall checks passed');
process.exitCode = failures ? 1 : 0;
