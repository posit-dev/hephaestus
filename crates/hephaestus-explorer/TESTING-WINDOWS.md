# Trying this on Windows

Developed on a Mac, where none of it can run. `cargo check --target
x86_64-pc-windows-msvc` catches wrong COM signatures and missing `windows`
crate features and nothing else.

These steps are ordered so each one rules out everything below it — please work
through them in order and stop at the first that fails, because a failure at
step 3 makes anything you observe at step 6 meaningless.

There are two separate things to test and they are independent: **the app**
(steps 1–3) and **the Explorer shell extensions** (steps 4–8). If you only have
time for one, step 3 is the most valuable, because it is the only *measurement*
nobody has been able to take.

## What a first pass already established

One run through this has happened (#46), so a second one has a shorter job.
Known to work: the app builds and runs, `ui/verify.mjs` passes, the DLL builds
and exports its four entry points, `regsvr32` succeeds elevated, rendering
works on the machine, and **thumbnails appear in Explorer**. Known to fail:
**the preview pane**, with no diagnostics at all. The registration named the
32-bit (WOW64) preview surrogate, which cannot load a 64-bit DLL; it names the
x64 one, so step 8 is the test of whether that was the whole story. Still open: **step 3 in a release build**, which was not
possible before and is the whole reason a default is a guess.

---

## 0. Prerequisites

- Windows 10 or 11, x64.
- **Visual Studio Build Tools** with the "Desktop development with C++"
  workload. Rust needs the MSVC linker, and this is the step people skip.
- Rust (`x86_64-pc-windows-msvc` is the default toolchain on Windows).
- `cargo install tauri-cli --version '^2'`
- **WebView2 runtime.** Present on Windows 11 and most Windows 10; the app
  will refuse to start without it.
- Node 18+, only for `node ui/verify.mjs`.
- For step 4's `dumpbin`, either a **Developer PowerShell for VS** (which puts
  it on `PATH`) or the full path under
  `C:\Program Files\Microsoft Visual Studio\…\VC\Tools\MSVC\…\bin\Hostx64\x64`.
- An **elevated** PowerShell for steps 5 onward. `regsvr32` writes to
  `HKEY_CLASSES_ROOT` and `HKLM`.
- [DebugView](https://learn.microsoft.com/sysinternals/downloads/debugview)
  from Sysinternals, for step 7. Nothing else can see inside a shell
  extension.

A test document first — there is none in the repo:

```powershell
cd <repo>
cargo run --example document_save --features document-write
# writes examples\document.hep
```

---

## 1. Does the app build and run?

```powershell
cd crates\hephaestus-viewer
cargo run --release -- ..\..\examples\document.hep
```

Expected: a window with a plot in it, titled `document.hep`. The shell stays
blocked until you close it — that is `cargo run` waiting, not a hang. Resizing
should re-lay-out the plot rather than stretch it, and the app should come up
in whatever light or dark mode the desktop is in.

`.hep` files are not associated with anything until the installer runs in step
9, so to open a second document use **File ▸ Open** or drag one onto the
window.

- **Nothing appears / it exits immediately.** Check WebView2 is installed. Also
  check for a leftover process — `Get-Process hephaestus-viewer` — because the
  single-instance plugin makes a second launch forward its arguments to the
  first and exit `0` silently, which looks exactly like a crash.
- **A window with an empty "No document open" state.** The argument did not
  arrive. Report it; that path is the one that had a bug on macOS.

Worth a minute each: drag another `.hep` onto the window; **Ctrl+O**,
**Ctrl+E**, **Ctrl+W**, **Ctrl+R**; drag the window edge and watch whether the
plot re-lays-out rather than stretching.

> On Windows a second document opens a **second window**, not a tab. That is
> expected — window tabs are a macOS feature, and a drawn tab strip for Windows
> is a known gap.

---

## 2. Does the frontend seam hold?

```powershell
node ui\verify.mjs
```

13 checks, all should pass. This is platform-independent, so a failure here
means something drifted rather than something Windows-specific.

---

## 3. ⭐ Measure the IPC transport — the one number that is a guess

This is the most valuable thing on the page. Every frame crosses from Rust to
the webview as raw bytes, and **the Windows cost is taken from an upstream
benchmark (~200 ms per 10 MB, tauri#11915) that nobody here has reproduced.**
The whole PNG-encoding fallback exists because of that number. If it is wrong,
a default should change.

**Use a release build, and check that it prints.** The first pass could only
get numbers out of a debug build, which makes this measurement unusable for
its purpose: PNG compression is the one term that a debug build inflates by
roughly an order of magnitude, and it is exactly the term being weighed. The
reason release printed nothing is fixed — a release build detaches from the
console so a double-clicked app has no terminal behind it, and it now attaches
back when `HEPHAESTUS_VIEWER_TRACE` is set. If you still see no `frame …` lines
in release, **say so and fall back to debug**, because that is a bug in the fix
rather than something you did.

```powershell
cd crates\hephaestus-viewer

# the default on Windows: PNG-encoded frames
$env:HEPHAESTUS_VIEWER_TRACE=1
cargo run --release -- ..\..\examples\document.hep

# then the same thing with raw pixels, in a fresh shell
$env:HEPHAESTUS_VIEWER_TRACE=1
$env:HEPHAESTUS_VIEWER_ENCODING="raw"
cargo run --release -- ..\..\examples\document.hep
```

Each frame prints a line like:

```
frame tab=1 seq=1 2200x1308 @192dpi PngFast 282479 bytes in 17.0ms
```

**Resize the window around for a few seconds in each mode**, then report:

1. The steady-state `in …ms` figures for each encoding (ignore the first
   frame — that is GPU setup).
2. Whether resizing *feels* different between them. This matters more than the
   numbers: the trace measures render plus encode, **not** the IPC transfer,
   so a large gap between "the numbers look the same" and "raw feels worse" is
   itself the finding.

For reference, measured on an M-series Mac at 2200×1308: raw 11.5 MB in
~10.6 ms, PNG 282 kB in ~17.0 ms — a ~50× compression ratio.

And from the first Windows pass, in a **debug** build at 2560×1311: raw
13.42 MB in 251 ms, PNG 209 kB in 1410 ms. The 64× ratio is trustworthy and
matches macOS. The times are not comparable to anything, for the reason above.

---

## 4. Does the shell-extension DLL build?

```powershell
cd crates\hephaestus-explorer
cargo build --release
```

This is the first time it has been **linked**, so this is a real risk step.

Then check the DLL actually exports what COM looks for — a `cdylib` should
export `#[no_mangle] pub extern "system"` functions, but verify rather than
assume:

```powershell
dumpbin /EXPORTS target\release\hephaestus_explorer.dll
```

You should see `DllGetClassObject`, `DllCanUnloadNow`, `DllRegisterServer`
and `DllUnregisterServer`. **If any are missing, stop** — nothing later can
work, and the fix is a `.def` file or `#[used]`/`dllexport` handling.

---

## 5. Does rendering work on this machine at all?

Before blaming the shell, prove the renderer works *outside* a surrogate
process. This isolates "the GPU works here" from "the GPU works inside
Explorer's sandbox", which is the failure I most expect:

```powershell
cd crates\hephaestus-thumbnailer
cargo run --release -- -s 512 -i ..\..\examples\document.hep -o $env:TEMP\t.png
```

Open `%TEMP%\t.png`. It should be the plot, 512 px on its longer edge.

- **This fails** → the problem is `vello-hybrid` on this machine (no D3D12
  adapter?), not the shell extensions. Report the error; everything below will
  fail too.
- **This works but step 8 does not** → the GPU is the surrogate problem, which
  is the case with a known fix (`Windows.Data.Pdf`, see `AGENTS.md`).

---

## 6. Register the extensions

**Elevated** PowerShell:

```powershell
cd crates\hephaestus-explorer
regsvr32 target\release\hephaestus_explorer.dll
```

A success dialog means the DLL loaded and `DllRegisterServer` returned `S_OK`.
An error dialog names the failure.

Confirm what landed:

```powershell
reg query "HKCR\.hep\ShellEx" /s
reg query "HKCR\CLSID\{7E1B4C2A-9D3F-4A61-8B52-6C0E9A47D310}" /s
reg query "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\PreviewHandlers" /v "{7E1B4C2B-9D3F-4A61-8B52-6C0E9A47D310}"
```

Then make Explorer notice. It caches handlers hard and this is the single most
common reason a correct extension appears to do nothing:

```powershell
taskkill /f /im explorer.exe; Start-Process explorer.exe
Remove-Item "$env:LocalAppData\Microsoft\Windows\Explorer\thumbcache_*.db" -Force -ErrorAction SilentlyContinue
```

---

## 7. Turn on the diagnostics before testing

The extensions run inside `dllhost.exe` and `prevhost.exe`, so there is no
console. Build with the diagnostic channel and watch it:

```powershell
cargo build --release --features diagnostics
regsvr32 /s /u target\release\hephaestus_explorer.dll
regsvr32 target\release\hephaestus_explorer.dll
taskkill /f /im explorer.exe; Start-Process explorer.exe
```

Run **DebugView elevated**, and turn on **Capture → Capture Global Win32**
(without it you see nothing from a surrogate). Lines are prefixed
`[hephaestus]`.

You should see `DllGetClassObject`, then `initialized with N bytes`, then a
render line. Where it stops tells you which step failed.

---

## 8. The actual tests

Put `examples\document.hep` somewhere ordinary like `Documents`.

**Thumbnail** — switch the folder to **Large icons** or **Extra large icons**.
Expected: the plot as the icon instead of a generic document page.

**Preview pane** — press **Alt+P**, then select the file. Expected: the plot,
and **it should re-lay-out as you drag the pane's divider** — axis labels
repositioning and tick counts changing, not a picture being stretched. This is
the only preview in the project that reflows, so it is worth looking at
closely.

**This is the acceptance test for the preview pane.** The first pass got "This
file can't be previewed" and **no diagnostics at all** — not even the
`DllGetClassObject` line, which runs before anything else in our code. The DLL
was never activated, and the registration explains why: the class's `AppID`
named `{534A1E02-D58F-44f0-B58B-36CBED287C7C}`, the WOW64 `prevhost.exe`, a
32-bit process that cannot load a 64-bit DLL. It names
`{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}`, the x64 surrogate.

**8a. Confirm the surrogate, then look.** After step 6 or 7's `regsvr32`:

```powershell
reg query "HKCR\CLSID\{7E1B4C2B-9D3F-4A61-8B52-6C0E9A47D310}" /v AppID
```

It should read `{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}`. If it still shows
`{534A1E02-…}`, the DLL registered is an old build — rebuild, re-register and
restart Explorer before going on.

Then, with DebugView capturing, select the file with the Preview Pane open.
**Passing** is both of:

- the plot in the pane, re-laying-out as the divider is dragged; and
- in DebugView, `DllGetClassObject: creating a factory for Preview`, then
  `preview: initialized with N bytes`, `preview: DoPreview` and a
  `preview: rendered …` line.

If DebugView now shows `[hephaestus]` lines but the pane is still wrong, the
fault is in `preview.rs` and the last line names where — report the tail.

While you are there: does a fast drag of the divider feel laggy? There is
deliberately no debounce on re-render, and whether one is needed is an open
question.

**8b. Only if 8a is still silent.** The surrogate was not the whole story, and
two fallbacks split what is left. First, take the surrogate out entirely and
let the handler load in-process (a diagnostic, not a fix: a crash then takes
the desktop with it, so re-run `regsvr32` afterwards to put the value back):

```powershell
reg delete "HKCR\CLSID\{7E1B4C2B-9D3F-4A61-8B52-6C0E9A47D310}" /v AppID /f
taskkill /f /im explorer.exe; Start-Process explorer.exe
```

Any `[hephaestus]` line after that moves the fault into code we can read.
Second, install first (step 9) and look again: a preview handler can be
resolved through the file *association*, and in the first pass `.hep` had no
ProgID because `regsvr32` had been run by hand before the installer ever had.

**8c. Clipboard copy.** In the viewer, open the document and press
**Ctrl+Shift+C** (or Edit ▸ Copy Plot), then paste into PowerPoint and into
any other app handy. Expected: PowerPoint takes the **SVG** flavor — the
object stays sharp when resized, and right-click → *Convert to Shape* is
offered — and apps with no SVG support fall back to the PNG. The copy
registers two formats, `image/svg+xml` and `PNG`; the SVG name in
particular is only believed, not confirmed, against a real Office install.
If PowerPoint pastes pixels where vectors were expected, the name is wrong:
run a clipboard inspector (or `Get-Clipboard -Format` won't help; use
InsideClipboard / Free Clipboard Viewer) after a copy and report exactly
which registered formats are present.

**Diagnostics to expect if it silently does nothing:**

| symptom | what it means |
| --- | --- |
| DebugView silent for a *thumbnail* | the shell is not loading the class — registration or CLSID problem |
| DebugView silent for a *preview* | the class is not being activated; check the `AppID` in 8a, then run 8b |
| `initialized with N bytes` then nothing | rendering failed inside the host — almost certainly the GPU |
| `no GPU adapter` | confirms it; see `AGENTS.md` for the `Windows.Data.Pdf` alternative |

Task Manager is not a useful signal either way: a thumbnail handler is loaded
by Explorer itself rather than a surrogate, so no `dllhost.exe` appears for
one, and `prevhost.exe` is usually already running for some other file type.

---

## 9. The installer, last

Only once the pieces work by hand:

```powershell
cd crates\hephaestus-viewer
.\package-windows.ps1
```

A fresh PowerShell refuses to run an unsigned local script; the first pass
needed `Set-ExecutionPolicy -Scope CurrentUser RemoteSigned` once.

Then install the NSIS package from `target\release\bundle\nsis\`, and check
the extensions registered themselves without `regsvr32` being run by hand —
`packaging\installer-hooks.nsh` should have done it. Uninstall and confirm they
are removed.

Note the installer will not be Authenticode-signed, so SmartScreen will warn.
That is expected and unrelated.

---

## What to send back

Even a partial run is useful. Most valuable first:

1. **The step 3 numbers from a release build**, and how each encoding felt.
   This is a real measurement replacing a guess, and it is the one thing the
   first pass could not get.
2. **Whether the preview pane passes 8a** — the plot, and the
   `creating a factory for Preview` line. If not, which part of 8b changed
   anything. One `[hephaestus]` line where there were none is the whole result.
3. **Where you stopped**, and the exact error or DebugView tail.
4. Anything about the *app* (steps 1–2) that felt wrong, especially around
   window management, since Windows gets separate windows where macOS gets
   tabs.

Do not spend time trying to fix the shell extensions. Report where it stops;
the failure modes are enumerated in `AGENTS.md` under "What to check first"
and most of them have a known remedy.
