<img src="assets/icon.svg" width="64" height="64" alt="">

# QuickFS

Send files of any size straight to your other devices. For macOS, Windows, Linux
and iPhone.

QuickFS is a small window: pick a device, drop files on it, and they're on their way.
There is also a command line version that does the same, and an [iPhone app](#on-an-iphone).

- **No size limit.** Files go directly from disk to disk, so memory use stays the same
  whether you send a photo or a terabyte.
- **Anywhere.** Devices on the same network find each other. Devices elsewhere connect
  over the internet, with nothing to set up.
- **No account, no cloud.** Files go straight to the other device and aren't stored
  anywhere in between.
- **Your own server**, if you want one. Any of your devices can be it. It connects the
  others and keeps files for the ones that are offline.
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

**Updates:** when there is a new version, a green **Update** button appears at the top of the
window. It downloads the new version from here, checks it, replaces the old one and starts it.
QuickFS looks for new versions when it starts and every few hours, unless **Reach devices
anywhere** is off.

For the iPhone, there is `QuickFS-iphone.ipa`. It isn't signed, so you have to sign it with
your own Apple account before an iPhone takes it, for example with
[Sideloadly](https://sideloadly.io) or [AltStore](https://altstore.io). It needs iOS 16 or
newer, and no special permissions from Apple.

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

The icon with three dots shows a picture of your devices and how they're connected.
Choose one there to send files to it.

The gear at the top opens the settings, where you choose the folder received files go to
(Downloads, unless you change it), take back the permission to send you files, turn off
the connection to devices on other networks, and set up [your own server](#your-own-server).

**Closing the window doesn't quit QuickFS.** It stays in the tray, or in the menu bar of a
Mac, and keeps receiving files. Click the icon there to get the window back, or choose
**Quit** in its menu. Two settings change this:

- **Keep in tray when closed** is on at first. If you turn it off, closing the window quits
  QuickFS.
- **Start when you log in** is off at first. QuickFS then starts in the tray, without its
  window.

Some Linux desktops have no tray, such as GNOME without the
[AppIndicator extension](https://extensions.gnome.org/extension/615/appindicator-support/).
There, the window is minimized instead.

Other devices on the network can see your device's name and ID, but can't send you
anything without your yes.

### On an iPhone

The app looks and works like the window. When you open it for the first time, allow it to
find devices on your local network.

- **To send**, select a device and choose **Photos** or **Files**. Photos and videos are sent
  as they are, and nothing is converted. In other apps, share a file and choose
  **Open in QuickFS**.
- **What you receive** is under the icon with the tray, and in the Files app under
  *On My iPhone → QuickFS*. To put a photo into your library, open it there, tap the share
  button and choose **Save Image**.

iOS stops apps soon after you leave them. So keep QuickFS open until everything is sent, and
open it to receive. With [your own server](#your-own-server) you don't have to think about
that as much: files sent to your iPhone wait there until you open QuickFS the next time. An
iPhone can't be the server itself.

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

quickfs set role server          Make this device the server (or client again)
quickfs set server <address>     Use a server on this device (none to stop)
quickfs cancel <device>          Take back files that are pending on the server
quickfs register <device>        On the server: let a device use it
quickfs unregister <device>      On the server: take that back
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
`quickfs set internet off`. QuickFS then contacts nothing outside it, not even to look for
updates.

If a device can already be reached some other way, such as a VPN or a forwarded port, you
can add its address to the ID, like `7K3M-Q9XD-2VTA@100.64.0.7`.

### Your own server

Every device is either a client, which is the default, or a server. A server can do all a
client can. It also connects your devices to each other, so QuickFS doesn't use iroh's
servers anymore, and it keeps files for devices that are offline.

1. On the device that is always on, open the settings and choose **Server**. It shows the
   address to enter on the others. Without a window, run `quickfs set role server` and
   keep `quickfs receive` running.
2. On each other device, enter that address under **Own server** in the settings, or run
   `quickfs set server <address>`.
3. The server asks whether to let the device in. Without a window, run
   `quickfs register <ID>` there.

Devices on other networks have to reach the server on TCP port 47820. At home, forward
that port to it in your router, and enter your public address or a domain name on the
other devices. On a rented server, open the port in its firewall, for example with
`sudo ufw allow 47820/tcp`.

Registered devices show up under **On your server**. When you send files to one that is
offline, they go to the server and are marked **pending…** until the device is back and
gets them. You're told when that happened. Until then the × next to them takes them back.

The server can't read any of this. Files and their names are encrypted for the device
they're for, also while they wait. What it does see is which devices are registered, when
they're online, and who sends how much to whom. Being registered doesn't let a device send
files to the others. Each of them still has to say yes.

Devices on the same network still talk directly.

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

For the iPhone app, you need a Mac with Xcode 26 and Rust. `ios/build.sh` builds the unsigned
`out/QuickFS-iphone.ipa`, and `ios/test.sh` tries the app out in a simulator. You can also open
`ios/QuickFS.xcodeproj` in Xcode, choose your team, and run it on your iPhone.

`cargo test --workspace` runs the tests. Pushing a tag such as `v0.1.0` builds QuickFS for every
system and publishes a release.

[PROTOCOL.md](PROTOCOL.md) describes how devices talk to each other, for anyone writing
another app that should work with QuickFS.

QuickFS is based in part on the work of the FLTK project (<https://www.fltk.org>).
