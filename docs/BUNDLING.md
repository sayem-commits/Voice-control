# Bundling: exact runtime contents

What ships, where it comes from, and what must sit next to
`voice-control.exe`. **Nothing in this document is committed to git** —
`scripts/get-runtime.ps1` and `scripts/get-model.ps1` fetch everything
into the git-ignored `runtime/` and `models/` directories; CI does the
same inside the runner. `.gitignore` enforces this (`/runtime/`,
`/models/`, `*.zip`, `*.exe`).

## 1. Vosk native runtime — `vosk-win64-0.3.45.zip`

- Source: <https://github.com/alphacep/vosk-api/releases/download/v0.3.45/vosk-win64-0.3.45.zip>
  (14,882,445 bytes). Fetched by `scripts/get-runtime.ps1`
  (prints the SHA-256; pin it with `-ExpectedVoskZipSha256 <hash>`).
- License: Apache-2.0 (Vosk).

Contents used:

| File | Needed at | Purpose |
|---|---|---|
| `libvosk.dll` | build (link via `libvosk.lib`) + **runtime, beside exe** | the recognizer itself |
| `libvosk.lib` | build only | MSVC import library for linking |
| `libgcc_s_seh-1.dll` | **runtime, beside exe** | MinGW gcc runtime libvosk was built with |
| `libstdc++-6.dll` | **runtime, beside exe** | MinGW C++ runtime for libvosk |
| `libwinpthread-1.dll` | **runtime, beside exe** | MinGW pthread runtime for libvosk |
| `vosk.h` | reference | C header (not needed to build the Rust crate) |

`scripts/get-runtime.ps1` copies the five binaries (+ header) into
`runtime\vosk-lib\`. `build.rs` adds that directory (or `$VOSK_LIB_PATH`)
to the link search path when `--features vosk-engine` is on, and makes a
best-effort copy of the four DLLs next to the freshly built exe for
`cargo run` convenience. The *authoritative* copies are made by
`scripts/stage-bundle.ps1` (portable zip + installer) — if the DLLs
aren't beside the exe, Windows' loader fails before `main()` runs.

## 2. Speech model — `vosk-model-small-en-us-0.15.zip`

- Source: <https://alphacephei.com/vosk/models/vosk-model-small-en-us-0.15.zip>
  (41,205,931 bytes, SHA-256
  `30F26242C4EB449F948E42CB302DD7A686CB29A3423A8367F99FF41780942498` —
  pinned and verified in `scripts/get-model.ps1`).
- License: Apache-2.0 (Alpha Cephei). This small model is required:
  only small models support Vosk's grammar (`new_with_grammar`) mode.
- Installs to `models\vosk-model-small-en-us-0.15\` with (among others)
  `am\final.mdl`, `conf\`, `graph\`, `ivector\`, `nn\`, `rescore\` —
  copied verbatim; the app only checks `am\final.mdl` exists.
- In the installer it is the optional *Speech model* component
  (~40 MB); without it the app starts and explains how to fetch it.

## 3. Microsoft Visual C++ runtime (for the Rust binary)

`voice-control.exe` is built with MSVC and needs the VC++ 2015–2022
x64 redistributable (`VCRUNTIME140.dll`, `VCRUNTIME140_1.dll`,
`MSVCP140.dll` — installed system-wide by the redist, **not** copied
into the app dir):

- Payload: `vc_redist.x64.exe` from
  <https://aka.ms/vs/17/release/vc_redist.x64.exe> (fetched by
  `scripts/get-runtime.ps1` into `runtime\`; hash printed, not pinned —
  Microsoft reissues it).
- Installer: staged to `{tmp}`, run silently (`/install /quiet
  /norestart`, `waituntilterminated`) from `[Run]` in
  `installer/voice-control.iss`.
- Portable zip users must install the redistributable themselves
  (documented in README); CI runners have it preinstalled.
- The Universal CRT (`api-ms-win-crt-*.dll`) is inbox on Windows 10 —
  nothing to bundle.

## 4. Layouts

Installed (`%LOCALAPPDATA%\Programs\VoiceControl\`, per-user):

```
voice-control.exe
libvosk.dll  libgcc_s_seh-1.dll  libstdc++-6.dll  libwinpthread-1.dll
config.toml                      (onlyifdoesntexist — upgrades preserve it)
models\vosk-model-small-en-us-0.15\am\final.mdl  …   (optional component)
unins000.exe                     (Inno Setup uninstaller)
```
Audit log lives **outside**: `%LOCALAPPDATA%\VoiceControl\audit.jsonl`
(survives uninstall intentionally).

Portable zip: identical minus `unins000.exe`, plus `vc_redist.x64.exe`
in the archive root for first-run convenience (not needed beside the exe
after the redist is installed).

Staging dir (`staging\`, produced by `scripts/stage-bundle.ps1`) is
exactly the portable layout; Inno Setup consumes it via `/DBuildDir=`.

## 5. Build-time wiring

```powershell
$env:VOSK_LIB_PATH = "$PWD\runtime\vosk-lib"   # or rely on the default runtime\vosk-lib
cargo build --release --target x86_64-pc-windows-msvc --features windows-live
```

`build.rs` (only under `vosk-engine`): emits
`cargo:rustc-link-search` + `rustc-link-lib=libvosk` (matching vosk-sys's `#[link(name = "libvosk")]`; the file on disk is `libvosk.lib`) from
`$VOSK_LIB_PATH`/`runtime\vosk-lib`, warns if `libvosk.lib` is missing,
and best-effort copies the four DLLs next to the built binary.

## 6. Pinning & updating

- **Model**: hash pinned in `scripts/get-model.ps1`. Update URL+pin
  together after verifying at alphacephei.com.
- **Vosk zip**: pass `-ExpectedVoskZipSha256` (printed by the script on
  first fetch) in CI/your environment after first pinning; bump
  `-VoskVersion` deliberately (check `libvosk` ABI vs the `vosk` crate
  0.3.x and re-run the grammar tests).
- **VC++ redist**: floats with Microsoft's current release by design;
  the installer always runs the staged payload silently.
- **Rust crates** (`cpal 0.15`, `enigo 0.2`, `vosk 0.3`): resolved from
  `Cargo.toml` ranges; commit `Cargo.lock` updates via normal PR flow.
  API usage points are concentrated in `src/audio.rs`,
  `src/engine.rs`, `src/executor.rs` — bump those three files' call
  sites if a major version changes APIs.

## 7. CI verification (build-windows.yml)

Fresh download of §1–§3 → release build → stage → portable smoke tests
(`--version`, `--list-commands`, `--simulate-text … --dry-run` incl.
exit-code checks and audit assertions) → Inno compile → silent install
→ installed-app smoke test (exe + `libvosk.dll` + `config.toml` + model
asserted present) → silent uninstall → asserts `voice-control.exe` is
gone. Artifacts: `VoiceControl-Setup-0.1.0.exe` and the portable zip.
