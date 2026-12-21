# QuickFS protocol, version 2

Everything another app needs in order to talk to QuickFS.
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

Devices on other networks are found [by their ID alone](#over-the-internet), or
[through a server](#servers) if one is set.

On iOS this works with `NWBrowser` (use `bonjourWithTXTRecord` to get the names) and
`NWListener`, or with the functions in `dns_sd.h` as in the iPhone app here
([bonjour.rs](src/discovery/bonjour.rs)). That needs no multicast entitlement. List `_quickfs._tcp` under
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

## Over the internet

Devices that aren't on the same network connect with [iroh](https://www.iroh.computer) 1.x,
which finds a way through routers and falls back to a relay. It has bindings for Swift and
Kotlin. Use its default (n0) lookup servers and relays, and the ALPN `quickfs/2`.

The secret key of a device's iroh endpoint is

    SHA-256("quickfs/2 internet " ‖ ID)

with the 12 characters of the ID and no dashes. A sender works out the receiver's public
key, its iroh endpoint ID, in the same way and connects to that. Only the program that
accepts files may use this key. One that just sends should use a random key, because
relays only serve one endpoint per key.

Since the ID isn't secret, neither is this key. It says where to find a device and proves
nothing: someone who knows an ID can stand in the way of a connection, but can't pass for
the device or read anything. That is what the handshake above is for, and it's just as
necessary here. The sender opens one bidirectional stream and both sides use it exactly
like the TCP connection, with two differences:

- During a transfer the receiver sends `P` with the number of bytes of `D` it got so far,
  whenever it got another 128 KiB or the last `P` was 200 ms ago. The sender needs this to
  show how far it really is, and to keep no more on the way than arrives in a few seconds.
  It must allow for at least 256 KiB, or both sides would wait for each other.
- To call off a transfer the sender closes the iroh connection with the error code 1,
  because an `X` would have to wait behind all that data.

Connections that are closed without opening a stream are how devices check whether another
one is online.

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
| `P` progress | receiver | `u64` bytes of data received so far. [Over the internet](#over-the-internet) and through [servers](#servers) only |
| `S` saved | receiver | empty |
| `X` abort | either | the reason, to show to the user |

Once its offer is accepted, the sender sends an `F` for each file, followed by exactly as
many bytes of `D` as it announced, and an `E` at the end. The receiver answers `S` once
everything is on disk.
Before that it only speaks to report progress, or to abort, so a sender should look out for
`X` now and then.

Flags: `1` the file is executable, `2` this is a folder (size 0, no data).

Paths are relative and use `/`. The receiver must refuse paths with empty parts,
`.` or `..`, and replace characters its system can't store. Files that belong
together, those with the same first path part, have to be sent one after the other.

There is no limit on file size other than what fits in a `u64`.

## Servers

A device can act as a server for others. It listens for them on the same TCP port as for
everything else, and they connect to it like to any device, with the handshake above. A
client is told the server's address by its user, along with the ID or without. Without, it
remembers the ID that answers the first time and accepts no other from then on. A device
that has a server doesn't use iroh.

What a client wants is in the first message of a connection:

| Kind | Body | Answer |
| --- | --- | --- |
| `J` join | `1` to ask to be registered, else `0` | `Y`. The connection stays open, see below |
| `Q` look | the same | `Y`, then one `V` |
| `C` call | ID | `Y`, then the connection leads to that device. Or `X` if it's offline |
| `T` take | `u64` number of a call | `Y`, then the connection leads to the caller |
| `M` post | ID | `Y` with that device's 32 byte public key and a 16 byte letter ID |
| `G` collect | letter ID | the letter |
| `W` forget | letter ID | `Y` |

IDs are the 12 characters without dashes. `N` means that the client isn't registered. If it
asked to be, the server's owner has 2 minutes to say yes, like with
[permissions](#permission). Someone who said no shouldn't be asked again and again, so send
`0` after that. Being registered has nothing to do with being allowed to send files.

A device that isn't a server answers all of these with `X`.

### Staying in touch

A client that accepts files keeps a connection open that began with `J`. The server counts
it as online for that long. On this connection the server sends

- `V` view, at first and whenever something in it changed:
  - `u16` number of devices, and for each its ID, a byte that is `1` if it's online, and its
    name after a byte with the name's length. The server itself comes first.
  - `u16` number of letters waiting for this client, and their IDs.
  - `u16` number of letters from this client, and for each its ID and a byte: `0` pending,
    `1` delivered, `2` refused.
- `R` ring, with the `u64` number of a call. Someone wants to connect.
- `I` ping, every 20 seconds. The client sends one back. Either side hangs up after 60
  seconds of silence.

### Calls

To reach a device through the server, a client sends `C`. The server rings that device,
which has 8 seconds to open a new connection and send `T`. After the `Y` on both sides the
encryption between client and server ends, and the server passes bytes on in both
directions without looking at them. The caller now starts another handshake, this time with
the device it called, and everything goes on as if they were connected directly. As over
the internet, the receiver reports its progress with `P`.

### Letters

Files for a device that is offline are left on the server as a letter. A letter is what the
sender would send during a transfer, `O`, `F`, `D` and `E`, without waiting for answers. It
is encrypted for the receiver with the one-way handshake `Noise_X_25519_ChaChaPoly_SHA256`,
the prologue `quickfs/2 letter`, and the sender's device name as the payload. As always, a
`u16` length comes before each Noise message.

The sender asks for the receiver's public key with `M` and **must** check that it hashes to
the ID it wanted. It then sends the letter's bytes as the bodies of `D` messages, cut up in
any way, and `E`. The server reports progress with `P` and answers `S` once it has stored
everything.

The receiver learns about the letter from the next `V` and sends `G` on a new connection.
The server sends the beginning of the letter, up to 4096 bytes, as one `D`. From that the
receiver learns who it's from and what's in it. It asks its owner if necessary, and answers
`Y` or `N`. After `Y` the server sends the rest as `D` messages and `E`, and the receiver
answers `S` once it has saved the files. If it hangs up without an answer the letter stays,
so that it can try again later.

The server deletes letters that were delivered or refused, but keeps telling the sender what
became of them until it sends `W`. The sender can also send `W` earlier, to take the letter
back.

The server knows who sends letters to whom and how big they are, and nothing else about
them. It could hold them back, or deliver one twice, but not change or make up any.
