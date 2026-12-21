# QuickFS protocol, version 2

Everything another app, such as one for a phone, needs in order to talk to QuickFS.
All numbers are big-endian. All text is UTF-8.

## Device ID

Each device has a permanent X25519 key pair. Its ID is the first 60 bits of

    SHA-256("quickfs/1 id" ‖ public key)

as 12 characters of [Crockford base32](https://www.crockford.com/base32.html)
(`0123456789ABCDEFGHJKMNPQRSTVWXYZ`), shown as `XXXX-XXXX-XXXX`. When reading an ID,
ignore dashes, spaces and case, and take `O` as `0` and `I` or `L` as `1`.

IDs are not secret. They let you check that a device is the one it claims to be.
Whether it may send files is decided by [asking](#permission).

## Finding devices

A device that accepts files announces the Bonjour (mDNS) service `_quickfs._tcp`
in `local.`. The instance name is its ID, such as `7K3M-Q9XD-2VTA`, and the TXT record
has its name under the key `name`, up to 200 bytes. Browse for the service to list the
devices on the network. Anyone can announce any name, so show it but don't trust it.

The default TCP port is 47820. Devices listen on IPv4.

On iOS this works with `NWBrowser` (use `bonjourWithTXTRecord` to get the names) and
`NWListener`, and needs no multicast entitlement. List `_quickfs._tcp` under
`NSBonjourServices` in the app's `Info.plist`.

## Connecting

The sender opens a TCP connection and both sides run the
[Noise](https://noiseprotocol.org/noise.html) handshake
`Noise_XX_25519_ChaChaPoly_SHA256`, with the prologue `quickfs/2` and each device's
permanent key pair as its static key.

Every Noise message, during the handshake and after it, is sent as a `u16` length
followed by that many bytes. The payloads of the three handshake messages are:

1. sender: empty
2. receiver: its device name
3. sender: its device name

After message 2 the sender **must** check that the receiver's public key hashes to
the ID it wanted, and hang up if not. The receiver works out the sender's ID from its
public key in the same way.

## Permission

The sender's first message is either

- `A` ask: may I send you files? Used when someone adds a device. Or
- `O` offer: I have files for you now.

Either way the receiver answers `Y` if this ID is allowed to send files, or `N` if not.
If it doesn't know the ID yet it asks its owner, who has 2 minutes, and remembers a yes.
Hanging up withdraws the question. After a no, QuickFS refuses the device for 30 seconds
without asking again.

After `N`, or `Y` to an `A`, the conversation is over. After `Y` to an `O`, the transfer
starts. The sender must not send anything else before it has the answer.

## Transferring

Each decrypted message is one byte for its kind, then a body of up to 65,518 bytes.

| Kind | From | Body |
| --- | --- | --- |
| `A` ask | sender | empty |
| `O` offer | sender | `u64` number of files, `u64` total bytes. For showing progress only |
| `F` file | sender | `u8` flags, `u64` size, `u64` modification time in Unix seconds (0 if unknown), path |
| `D` data | sender | the next bytes of the current file |
| `E` end | sender | empty |
| `Y` yes | receiver | empty |
| `N` no | receiver | empty |
| `S` saved | receiver | empty |
| `X` abort | either | the reason, to show to the user |

Once its offer is accepted, the sender sends an `F` for each file, followed by exactly as
many bytes of `D` as it announced, and an `E` at the end. The receiver answers `S` once
everything is on disk.
Before that it only speaks to abort, so a sender should look out for `X` now and then.

Flags: `1` the file is executable, `2` this is a folder (size 0, no data).

Paths are relative and use `/`. The receiver must refuse paths with empty parts,
`.` or `..`, and replace characters its system can't store. Files that belong
together, those with the same first path part, have to be sent one after the other.

There is no limit on file size other than what fits in a `u64`.
