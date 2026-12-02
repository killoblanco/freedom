# Freedom

Native macOS app, written in Rust, that shows what is filling your disk and frees space safely.

- **Disk grid** in the style of GitHub's contribution graph, one colour per group (apps, app data, dev caches, media, documents, trash, free). Click a colour to list its biggest items.
- **System folders are skipped by default**: anything protected by SIP plus a fixed list (`/System`, `/Library`, Keychains, iCloud Drive, Mail, Photos…). A toggle shows them read-only; the delete code refuses them regardless of the UI.
- **Language and package-manager pruning**: detects npm, pnpm, Yarn, Bun, Deno, Cargo, Go, pip, uv, Conda, Gradle, Maven, Dart/Flutter, Composer, CocoaPods, Homebrew, Xcode and Docker, shows their cache size and runs each tool's own prune command (shown before confirming).
- **Trash first**: «Mover a Papelera» is the default; «Borrar definitivamente» and «Vaciar Papelera» ask for an explicit "can't be undone" confirmation.

## Build

Requires Rust (`brew install rustup && rustup default stable`).

```sh
cargo test
./bundle.sh            # builds target/Freedom.app (ad-hoc signed)
open target/Freedom.app
```

Then grant **Full Disk Access** to Freedom in System Settings › Privacy & Security, or some folders (Mail, containers, the Trash) can't be read.

Built with [egui/eframe](https://github.com/emilk/egui), [jwalk](https://github.com/Byron/jwalk) and [trash](https://github.com/Byron/trash-rs).

## License

MIT, see [LICENSE](LICENSE).
