# Contributing to PowerChord

Reports and pull requests in English or Turkish are welcome. For a hardware report, include the exact model, kernel, desktop session and the control you tried. Distinguish simulated behavior, real sensor reads and confirmed hardware changes. Remove usernames, serial numbers, process names and private paths from logs.

## Local checks

For the full release check, install Python 3, run `npm --prefix apps/powerchord-gui ci` and then `./scripts/verify.sh`. See the [compatibility matrix](docs/COMPATIBILITY.md) and [development handoff](docs/HANDOFF.md).

Install the [desktop prerequisites](README.md#quick-start). From the repository root, run the frontend build before Cargo so Tauri has assets to embed.

```sh
npm --prefix apps/powerchord-gui ci
npm --prefix apps/powerchord-gui run check
npm --prefix apps/powerchord-gui run build
cargo build --locked --workspace
cargo test --locked --workspace
git diff --check
```

For UI changes, try the [opt-in mock daemon](docs/GUIDE.md#try-a-local-model-workload) at 900 × 620 and 1160 × 760. Verify keyboard focus, light and dark themes, and that profile switches keep both fan centers fixed at zero and four-digit RPM. Include a screenshot with simulated data.

For backend changes, prefer deterministic fixtures in the core crate. Cover missing capabilities and read-only behavior. Keep hardware-specific logic in the backend. Changes to the IPC contract may also need updates in the Tauri commands, TypeScript types and CLI.

Explain the behavior change, the checks you ran and what remains unverified. Follow the [security guide](SECURITY.md) for sensitive reports.
