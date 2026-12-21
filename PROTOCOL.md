# QuickFS protocol, version 1

Everything another app, such as one for a phone, needs in order to talk to QuickFS.
All numbers are big-endian. All text is UTF-8.

## Device ID

Each device has a permanent X25519 key pair. Its ID is the first 60 bits of

    SHA-256("quickfs/1 id" ‖ public key)

as 12 characters of [Crockford base32](https://www.crockford.com/base32.html)
(`0123456789ABCDEFGHJKMNPQRSTVWXYZ`), shown as `XXXX-XXXX-XXXX`. When reading an ID,
ignore dashes, spaces and case, and take `O` as `0` and `I` or `L` as `1`.

Whoever has a device's ID can send files to it, so an ID is never broadcast.
Two values are derived from the 12 characters without dashes, in capitals:

| Value | How |
| --- | --- |
| Tag | first 10 bytes of `SHA-256("quickfs/1 tag" ‖ ID)`, as 20 lowercase hex digits |
| Key | `SHA-256("quickfs/1 psk" ‖ ID)` |

## Finding a device

A device that accepts files announces the Bonjour (mDNS) service `_quickfs._tcp`
in `local.`, with its **tag** as the instance name. To find a saved device, browse
for the service and compare instance names with the tag of the ID you saved.

The default TCP port is 47820. Devices listen on IPv4.

On iOS this works with `NWBrowser` and `NWListener`, and needs no multicast
entitlement. List `_quickfs._tcp` under `NSBonjourServices` in the app's `Info.plist`.

## Connecting

The sender opens a TCP connection and both sides run the
[Noise](https://noiseprotocol.org/noise.html) handshake
`Noise_XXpsk0_25519_ChaChaPoly_SHA256`, with

- the prologue `quickfs/1`,
- the **receiving** device's key from the table above as the pre-shared key,
- each device's permanent key pair as its static key.

Every Noise message, during the handshake and after it, is sent as a `u16` length
followed by that many bytes. The payloads of the three handshake messages are:

1. sender: empty
2. receiver: its device name
3. sender: its device name

After message 2 the sender **must** check that the receiver's public key hashes to
the ID it wanted, and hang up if not. A receiver that can't decrypt message 1 hangs
up without answering.

The receiver can work out the sender's ID from its public key, so sending to a device
also lets that device send back.

Hanging up after the handshake is fine. It's how a device checks that another is there.

## Transferring

Each decrypted message is one byte for its kind, then a body of up to 65,518 bytes.

| Kind | From | Body |
| --- | --- | --- |
| `O` offer | sender | `u64` number of files, `u64` total bytes. For showing progress only |
| `F` file | sender | `u8` flags, `u64` size, `u64` modification time in Unix seconds (0 if unknown), path |
| `D` data | sender | the next bytes of the current file |
| `E` end | sender | empty |
| `S` saved | receiver | empty |
| `X` abort | either | the reason, to show to the user |

The sender sends one `O`, then an `F` for each file followed by exactly as many bytes
of `D` as it announced, then `E`. The receiver answers `S` once everything is on disk.
Before that it only speaks to abort, so a sender should look out for `X` now and then.

Flags: `1` the file is executable, `2` this is a folder (size 0, no data).

Paths are relative and use `/`. The receiver must refuse paths with empty parts,
`.` or `..`, and replace characters its system can't store. Files that belong
together, those with the same first path part, have to be sent one after the other.

There is no limit on file size other than what fits in a `u64`.
