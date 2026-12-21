<img src="assets/icon.svg" width="64" height="64" alt="">

# QuickFS

Send files of any size straight to your other devices. For macOS, Windows and Linux.

QuickFS is a small window: pick a device, drop files on it, and they're on their way.
There is also a command line version that does the same.

- **No size limit.** Files go directly from disk to disk, so memory use stays the same
  whether you send a photo or a terabyte.
- **Anywhere.** Devices on the same network find each other. Devices elsewhere connect
  over the internet, with nothing to set up.
- **No account, no cloud.** Files go straight to the other device and aren't stored
  anywhere in between.
- **Encrypted**, end to end. A new device has to ask before it can send you anything.
- **Light.** Native programs of around 10 megabytes, with no browser inside.

## Get it

Download the file for your system from the
[latest release](../../releases/latest), unpack it, and open QuickFS.

| System | What to open | First time |
| --- | --- | --- |
| macOS 11 or newer | `QuickFS.app` | The app isn't signed by a registered developer. If macOS refuses to open it, go to System Settings → Privacy & Security and choose **Open Anyway**. Allow it to find devices on your local network |
| Windows 10 or newer | `quickfs-gui.exe` | Choose **More info → Run anyway** if SmartScreen appears, then allow access when the firewall asks |
| Linux | `quickfs-gui` | If you use a firewall, open TCP port 47820 and UDP port 5353 |

`quickfs` is the command line version. Put it somewhere in your `PATH`.

## Use it

Open QuickFS on two devices on the same network.

1. They find each other. Under **On this network**, choose the device you want to send to.
2. The other device asks whether yours may send it files. Choose **Yes** there. You only
   do this once.
3. Select the device and drop files or folders on the window. A green bar shows how far
   the transfer is, on both sides.

A green dot means a device is ready to receive. Existing files are never overwritten.

If the other device is somewhere else, choose **Add by ID** and enter the ID shown at the
top of its window. The rest is the same.

To send in both directions, add each device on the other one.

The gear at the top opens the settings, where you choose the folder received files go to
(Downloads, unless you change it), take back the permission to send you files, and turn
off the connection to devices on other networks.

Other devices on the network can see your device's name and ID, but can't send you
anything without your yes.

### Command line

```
quickfs list                     Show saved devices and the ones nearby
quickfs add <device> [name]      Save a device and ask it for permission
quickfs send <device> <path>...  Send files or folders to a saved device
quickfs remove <device>          Forget a saved device

quickfs receive                  Accept files until you press Ctrl+C
quickfs allow <device>           Let a device send files here without asking
quickfs disallow <device>        Take that back
quickfs set <setting> <value>    Change name, folder (for received files), port
                                 or internet (on or off)
quickfs id                       Show this device's ID
```

The window and the command line share the same ID and saved devices.

### Over the internet

Like Syncthing, QuickFS needs no server of yours to reach a device on another network, but
it does get help from public ones. They belong to [iroh](https://www.iroh.computer), the
library QuickFS uses for this:

- A lookup server tells devices that know each other's ID how to get in touch.
- The devices then connect directly, through the routers on both sides.
- Where a router or firewall makes that impossible, a relay passes the data on. Relays are
  shared by everyone and limit how much they carry, so big files take longer that way.

Files, their names and your device's name are encrypted from one device to the other. The
servers can't read them, but they do see your IP address, when you're online and how much
passes through a relay. Anyone who has your ID can find out your device's name, its IP
address and whether it's online, and can ask to send you files. So only give your ID to
people you trust with that.

To stay on your own network, turn off **Reach devices anywhere** in the settings, or run
`quickfs set internet off`. QuickFS then contacts nothing outside it.

If a device can already be reached some other way, such as a VPN or a forwarded port, you
can add its address to the ID, like `7K3M-Q9XD-2VTA@100.64.0.7`.

## Build it

You need [Rust](https://rustup.rs) 1.91 or newer, CMake and a C++ compiler.

```
cargo build --release
```

On Debian or Ubuntu, first install the libraries the window needs:

```
sudo apt install cmake g++ pkg-config libx11-dev libxext-dev libxft-dev libxinerama-dev \
  libxcursor-dev libxrender-dev libxfixes-dev libpango1.0-dev libgl1-mesa-dev libglu1-mesa-dev
```

For just the command line version, which needs none of that:

```
cargo build --release --no-default-features
```

`cargo test` runs the tests. Pushing a tag such as `v0.1.0` builds QuickFS for every
system and publishes a release.

[PROTOCOL.md](PROTOCOL.md) describes how devices talk to each other, for anyone writing
another app that should work with QuickFS.

QuickFS is based in part on the work of the FLTK project (<https://www.fltk.org>).
