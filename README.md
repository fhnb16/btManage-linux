# btManage for Linux

A tray application that shows the battery levels of Bluetooth devices. Written in Rust with [Slint](https://slint.dev).

**Status: written, not yet run on Linux.** The devices come from BlueZ: the paired ones with the battery BlueZ reads from them, and the levels AirPods and Fast Pair earbuds broadcast, merged by the core as on Windows and Android. The earbuds in use are shown at the top with each battery; the other devices are listed under them, with a button to connect or disconnect the paired ones. `--demo` shows the interface with made-up data. What is planned is in [TODO.md](TODO.md).

BlueZ is reached through the system's own `busctl` and `bluetoothctl`, which every distribution with BlueZ has; the application keeps a discovery running while it is open.

Connected headphones are also reached over their maker's own protocol, on a channel the application opens itself (`src/vendor.rs`, `src/sdp.rs`, `src/btsocket.rs`): AirPods and Beats over AAP on L2CAP, and Sony, Bose, Samsung, Nothing, Soundcore, Huawei, OnePlus, JBL, Jabra, 1MORE, Baseus and the other makers the core knows over their serial port (RFCOMM, its channel found in the device's SDP record). The core reads the levels, in steps of 1 % where the headphones give them, and the noise modes, which show under the levels. Makers that speak over Bluetooth LE are not reached yet.

The developer console ("Developer console" at the bottom of the panel, `src/console.rs`) sends data of your own to a device and lists what comes back: GATT through BlueZ (the characteristics of the device, read, write, subscribe), an RFCOMM channel by its number (serial ports, AT commands), an L2CAP channel by its PSM (`0x1001` is AAP). Ready commands fill the fields. On Windows the window opens as a preview and does nothing.

Sharing with other btManage applications on the same network works through the core's `btmanage-share`, as on Windows and Android: the panel shows the pairing code of this computer, pairs with another device by its code, lists the devices heard, sends text, and sends a file given by its path. Items come only from paired devices. Received files go to `~/Downloads/btManage`.

## Build

Needs Rust (stable) and the btManage-core repository checked out next to this one:

```
btManage-core/
btManage-linux/
```

On Debian and Ubuntu, the system libraries:

```
sudo apt-get install pkg-config libfontconfig1-dev libfreetype6-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libgl1-mesa-dev libegl1-mesa-dev libdbus-1-dev
```

```
cargo build --release
./target/release/btmanage --demo
```

The tray icon uses the StatusNotifierItem protocol: KDE, Xfce and Cinnamon support it out of the box, GNOME needs the AppIndicator extension. Without a tray host the application runs as a plain window.

## Preview on Windows

The same crate builds on Windows and runs there in demo mode, as a way to look at the interface without a Linux machine:

```
cargo run --release
```

## Updates

At start the application asks GitHub for the latest release of this repository and, if it is newer, shows a line under the devices that opens the release page. Nothing is downloaded or replaced on its own. The request carries nothing but a fixed client name.

## CI and releases

`.github/workflows/build.yml` builds x86_64 and aarch64 binaries on Ubuntu 22.04, so they run with glibc 2.35 or newer, and a Windows preview. A push to `main` or `master` also publishes a release: the version is `version` from `Cargo.toml`, with a fourth number appended when that version has been released before. Pushing a tag `v1.2.3` releases exactly that version.

Because btManage-core is private, the workflow needs a repository secret `CORE_REPO_TOKEN`: a fine-grained personal access token with read access to the contents of btManage-core. Pull requests from forks are skipped, since they do not receive secrets.
