## SquirrelDisk 2.7.100

Fork release (`haukist/squirreldisk`) based on upstream SquirrelDisk **2.7.0**, focused on security and privacy hardening.

### Fork changes

#### Security & updater hardening
- **Auto-updater**: checks the fork repository (`haukist/squirreldisk`), disables `auto_install` by default, requires SHA-256 checksum verification for update downloads, validates release URLs strictly (HTTPS-only, requires tag and asset path segments), and hardens temporary directory creation.
- **Safety & deletion**: protects Windows credential directories, resolves 8.3 short names and parent symlinks during safety checks, removes Windows NTFS junctions and directory symlinks without descending, detects NTFS hardlinks and skips truncation when shared, hardens secure erase, and uses the Windows CSPRNG.
- **UI & external execution**: reveals Windows executables and scripts in Explorer instead of launching them, validates URLs passed to `os_open`, hardens `mdls`/`qlmanage` invocations, and gates debug hooks.
- **Remote & rclone**: prevents argument injection in `ssh`/`scp`/`rclone` invocations, hardens temporary directories, validates rclone installer versions, bounds allocations, and checks ZIP offsets.

#### Privacy
- **Sponsor network disabled**: disables all sponsor network communication, normalizes related settings, and removes unused remote sponsor fetch/cache helpers.

#### CI & releases
- Generates and attaches `.sha256` checksum files for all Windows and Linux release assets.
- Removes macOS CI and release jobs (Windows and Linux builds only).

### Upstream 2.7.0 highlights
Includes all upstream SquirrelDisk 2.7.0 features and fixes, such as the **Free up space** cleanup tool (with striped chart indicators), folder rescanning (`Ctrl+R`), full path on hover, calmer home screen, 30 FPS chart background throttling, and Windows/Linux fixes. See the upstream repository (`adileo/squirreldisk`) for the full 2.7.0 history.

### Downloads
- **Windows:** `SquirrelDisk-Windows.msi` (installer) or `squirreldisk-x86_64-pc-windows-msvc.exe` (portable), each with `.sha256`.
- **Linux:** `SquirrelDisk-x86_64.AppImage` (recommended, with `.zsync` and `.sha256`), `SquirrelDisk-Linux-x86_64.tar.gz` (with `.sha256`), or standalone `squirreldisk-x86_64-unknown-linux-gnu` (with `.sha256`).
- **Remote agents (Linux static musl):** `squirreldisk-agent-x86_64-unknown-linux-musl` and `squirreldisk-agent-aarch64-unknown-linux-musl` (each with `.sha256`).

> Note: macOS builds are not produced by this fork's CI.

### First launch
**Windows** — if you see "Windows protected your PC", click **More info → Run anyway**. For the portable `.exe` you can also right-click it → **Properties** → tick **Unblock**.

The `squirreldisk-agent-*` files are used automatically when scanning remote servers.
