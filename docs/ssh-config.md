# Telling ssh about a key

The key of a YubiKey or of the Secure Enclave has no file in `~/.ssh`: only
rosh's agent can sign with it. ssh finds it through the agent, and for many
setups nothing more is needed than the public key on the server. This page
has that, and the entry in `~/.ssh/config` that names the key.

## 1. The public key

Keys > Copy Public Keys puts a line for each key of the agent on the
clipboard. In a tab of rosh, `ssh-add -L` prints the same lines:

```
ssh-rsa AAAAB3... /home/me/.ssh/id_rsa
ecdsa-sha2-nistp256 AAAAE2... YubiKey 12345678 PIV
ecdsa-sha2-nistp256 AAAAE2... rosh Secure Enclave
```

Put the line of the key into a file of its own. The name is yours to
choose; `.pub` at the end is the custom.

```sh
ssh-add -L | grep YubiKey > ~/.ssh/yubikey.pub
ssh-add -L | grep "Secure Enclave" > ~/.ssh/enclave.pub
```

On Windows, in PowerShell:

```powershell
ssh-add -L | Select-String YubiKey | Set-Content $HOME\.ssh\yubikey.pub
```

This file is not secret.

## 2. The server

The same line goes into `~/.ssh/authorized_keys` on each server, as one
line. With a login that works already:

```sh
ssh-copy-id -f -i ~/.ssh/yubikey.pub user@server
```

or by hand: paste the line at the end of the file there.

## 3. `~/.ssh/config`

```
Host server
  HostName server.example.org
  User me
  IdentityFile ~/.ssh/yubikey.pub
```

`IdentityFile` with a public key file means: of the agent's keys, this
one. ssh asks the agent for the signature, and rosh asks for the PIN, a
touch or Touch ID.

### `IdentitiesOnly`

Without it, ssh offers the server every key of the agent, one after the
other, and a server closes the connection after a few wrong ones
("Too many authentication failures"). With

```
Host *
  IdentitiesOnly yes
```

ssh offers only the keys that an `IdentityFile` names. Two things follow:

* A key of the agent without an `IdentityFile` line is never offered. This
  is the usual reason for "the YubiKey is not used".
* As soon as one `IdentityFile` is given, the default files (`~/.ssh/id_rsa`,
  `~/.ssh/id_ed25519`, ...) are not tried any more. Name them too if they
  are wanted:

```
Host *
  IdentitiesOnly yes
  IdentityFile ~/.ssh/id_ed25519
  IdentityFile ~/.ssh/yubikey.pub
```

The keys are offered in this order.

## 4. Try it

```sh
ssh-add -L          # the agent's keys; the one wanted is among them
ssh -v server       # "Offering public key: ... agent" and "Server accepts key"
```

## When ssh does not use the agent

Look at these in a tab of rosh, in this order.

1. **Is the agent on?** Keys > ssh Agent has to be ticked. A tab that was
   open before it was first ticked does not know of the agent: open a new
   one.
2. **Does the tab point at rosh?** `echo $SSH_AUTH_SOCK` (PowerShell:
   `$env:SSH_AUTH_SOCK`) has to show a name with `rosh-agent` in it. If it
   shows something else, a start file of the shell sets it after rosh did:
   look for `SSH_AUTH_SOCK` in `~/.zshrc`, `~/.bashrc`, `~/.profile` or
   `~/.config/fish/config.fish`. Leave it alone inside rosh:

   ```sh
   # bash, zsh
   [ "$TERM_PROGRAM" = rosh ] || export SSH_AUTH_SOCK=...
   ```

   ```fish
   # fish
   if test "$TERM_PROGRAM" != rosh
       set -x SSH_AUTH_SOCK ...
   end
   ```

3. **Does `~/.ssh/config` send ssh elsewhere?** An `IdentityAgent` line
   names another agent, and `IdentitiesOnly` hides keys (see above).
   `ssh -G server` prints what ssh will use for a host.
4. **Is the key there?** `ssh-add -L` lists it. If the YubiKey is missing,
   tick Keys > Use YubiKey; if it has no key, see
   [A YubiKey for ssh](yubikey.md#make-the-key).
5. **Which ssh is it?** On Windows, OpenSSH for Windows
   (`C:\Windows\System32\OpenSSH\ssh.exe`) understands the agent's named
   pipe. The ssh of Git for Windows does not.
6. **Through another machine.** `ForwardAgent yes` lets an ssh on the
   server use rosh's agent. Only for servers you trust: whoever is root
   there can ask the agent for signatures while you are logged in.
