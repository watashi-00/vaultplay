# Changelog

## Unreleased

- Provision native Windows DLLs from
  `~/.local/share/sandbox-manager/host-dlls/{i386,x86_64}` into each
  Proton prefix before runs; `sandbox doctor` reports the provisioned
  count.
- Add **Use max** buttons to CPU and RAM limits in the game Sandbox
  panel and Settings defaults, filling all logical CPUs or total
  physical RAM.

## 0.2.0 — Rust rewrite

- Rewritten in Rust: `vaultplay-core`, `vaultplay-exec`, `vaultplay-cli`
  (`sandbox`) and a native Slint UI. The Python implementation is removed.
- Library schema v2 with per-entry quarantine, lock-protected atomic
  saves and unknown-key preservation; existing libraries migrate in place.
- Keyboard-complete UI, visible action errors, busy state with Stop,
  generic-parent mount guard, opt-in Steam cover lookup (off by default).
- Executor hardening: single display transport, GPU render nodes only,
  minimal `/sys` and `/etc` exposure, fail-closed profile removal,
  component-wise bind validation, environment allowlist, side-effect-free
  `doctor` and `--print-cmd`.
- CI, `.deb` packaging, MIT license with Slint attribution.

## 0.1.0 — Python/GTK4

- Initial isolated game library: bubblewrap + systemd cgroup scopes,
  Proton installs with automatic executable detection, cover art,
  per-game network/CPU/RAM controls, `sandbox` CLI.
