# A YubiKey for ssh

rosh signs with the key in slot 9a of a YubiKey's PIV applet. This page
goes from a new YubiKey to a login. The commands are those of `ykman`,
Yubico's tool; run them in a tab.

## Get ykman

| System | Command |
| --- | --- |
| Windows | `winget install Yubico.YubiKeyManagerCLI` |
| macOS | `brew install ykman` |
| Linux | the package `yubikey-manager`; `pcscd` has to run |

Or from <https://www.yubico.com/support/download/yubikey-manager/>. On
Windows the installer does not put `ykman` on the `PATH`: it is
`C:\Program Files\Yubico\YubiKey Manager CLI\ykman.exe`.

`ykman piv info` shows what the YubiKey has: the tries left for the PIN and
the PUK, and the key of each slot.

## PIN and PUK

The PIV applet has three secrets. A new YubiKey has the same ones as every
other, so change them before a key is made.

| | What it is for | New YubiKey | Length |
| --- | --- | --- | --- |
| PIN | asked for when the key signs; rosh asks for it | `123456` | 6 to 8 characters |
| PUK | unblocks a blocked PIN | `12345678` | 8 characters |
| Management key | asked for when a key is made or deleted | a known value; Enter takes it | |

### Set the PIN

```sh
ykman piv access change-pin
```

It asks for the old PIN (`123456` on a new YubiKey) and twice for the new
one. Three wrong PINs in a row block it.

### Set the PUK

```sh
ykman piv access change-puk
```

It asks for the old PUK (`12345678`) and twice for the new one. Write it
down and keep it apart from the YubiKey: it is needed only on the day the
PIN is blocked. Three wrong PUKs block the PUK as well, and then only a
reset is left (see "A blocked PIN").

### The management key

Leaving it as it is means that anybody who has the YubiKey in their hands
can make a new key in it or delete yours, without the PIN. They cannot use
or read your key. To close that:

```sh
ykman piv access change-management-key --generate --protect
```

`--generate` makes a random key and `--protect` stores it in the YubiKey
behind the PIN, so `ykman` asks for the PIN from then on and there is
nothing more to write down.

## Make the key

```sh
ykman piv keys generate --algorithm ECCP256 --pin-policy ONCE --touch-policy CACHED 9a yubikey-9a.pem
```

* The key is made in the YubiKey and cannot be taken out of it.
* `yubikey-9a.pem` is its public half. rosh reads that from the YubiKey
  itself, so the file can be deleted.
* `--pin-policy ONCE`: the PIN is asked for once after the YubiKey is
  plugged in. rosh keeps it until Keys > Lock Keys or until rosh quits.
* `--touch-policy CACHED`: a signature wants a touch, and for 15 seconds
  after it no second one. `ALWAYS` wants one each time, `NEVER` none.
* rosh uses P-256 (`ECCP256`), P-384 (`ECCP384`) and RSA 2048 (`RSA2048`).
* A key that is in the slot already is written over.

Then tick Keys > Use YubiKey. If it was ticked before, tick it off and on.

Next: [tell ssh about the key](ssh-config.md).

## A blocked PIN

Three wrong PINs block it. rosh never sends a PIN twice and shows the tries
that are left; other programs that use the YubiKey count as well.

```sh
ykman piv access unblock-pin
```

It asks for the PUK and for a new PIN. The key stays.

If the PUK is blocked too, the PIV applet can only be reset:

```sh
ykman piv reset
```

That deletes every PIV key in the YubiKey and puts PIN, PUK and management
key back to those of a new one. Start again at "PIN and PUK", and give the
servers the new public key. Other parts of the YubiKey (FIDO2, OTP,
OpenPGP) are not touched.

## When it does not work

* **"No YubiKey was found"**: is it plugged in? On Linux, does `pcscd`
  run? Another program may hold it: gpg's `scdaemon` is the usual one
  (`gpgconf --kill scdaemon`).
* **No touch in time**: the YubiKey blinks when it waits. ssh gives up
  after a while; try again.
* **The key is not offered**: see "When ssh does not use the agent" in
  [Telling ssh about a key](ssh-config.md#when-ssh-does-not-use-the-agent).
