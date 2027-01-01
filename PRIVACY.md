# Privacy policy of Dustterm

Last changed: 1 January 2027. It applies to Dustterm from version 0.1.12 on, on every system.

**In short:** Dustterm has no account, no telemetry, no advertising and no server of its own. What you save stays on your computer. The author receives no data from the program.

## What is stored on your computer, and why

Everything lies in one folder: `.dustterm` in your home folder (`%USERPROFILE%\.dustterm` on Windows), or `dustterm-data` next to the program in the portable version.

| Data | Why | Where |
| --- | --- | --- |
| Hosts: names, addresses, ports, user names, groups | to connect again | `hosts` |
| Passwords and private keys that you choose to save | to sign in without typing them | `secrets`, encrypted with XChaCha20-Poly1305 |
| Keys of the servers that you connected to | to notice a changed server | `known_hosts` |
| Command history: commands, their folders, host and time | the history panel and suggestions | `data/command.sqlite`, encrypted from version 0.1.16 on |
| Records of file transfers: paths and progress | to continue an interrupted transfer | `data` |
| Port forwards, snippets, settings, open tabs | to have them again at the next start | `data`, `snippets`, `settings.toml`, `workspace` |
| Recordings of a terminal, only if you start one | to read or play them later | `logs/sessions`, not encrypted |
| Log of the program, off by default; a crash is always written down | to find a fault | `logs`, deleted after 5 days unless you change it |
| The last answer about updates, a downloaded update | to install it | `updates` |

Commands that look as if they contain a password or a key are left out of the history. No program can recognize all of them, so check the history if you typed one.

By default the key of the encrypted data lies in the same folder, so whoever can read the folder can open the data. A master password, or a security key on Windows, closes it: **Settings → Key vault**. The [README](README.md#key-vault) describes how this works.

Dustterm shows and edits the contents of files that you open, and copies files that you tell it to copy. It keeps no other copies of them, except unfinished parts of a transfer at its target.

## What is sent, and to whom

- **Your servers and devices.** Dustterm connects to the hosts that you add and sends them what the connection needs: the user name, the password or a proof of the key, what you type, and the files that you transfer. SSH and SFTP are encrypted. Telnet is not, so others on the network can read it. What a server stores is up to its owner.
- **GitHub, for updates.** Once a day an installed or portable Dustterm asks GitHub for the newest release, and it downloads an update when you click. GitHub sees your IP address and the program name "Dustterm", nothing else from Dustterm. Turn the daily question off in **Settings → About → Updates**. GitHub's own [privacy statement](https://docs.github.com/site-policy/privacy-policies/github-privacy-statement) applies there.
- **Android phones.** If you turn this on, Dustterm talks to the `adb` program on your computer.

Nothing is sent to the author or to anyone else, nothing is sold and nothing is used for advertising. Links open in your browser only when you click them.

## Your choice

You can delete single hosts, saved passwords, recordings and the command history in the program. To delete everything, close Dustterm and delete the folder named above. Uninstalling leaves that folder, so that your data survives a new installation.

## Changes and questions

A change of this policy appears on this page, and its [history](https://github.com/cosmicDustOfLightLength/Dustterm/commits/master/PRIVACY.md) shows what was different before. Ask in the [issues](https://github.com/cosmicDustOfLightLength/Dustterm/issues); they are public, so do not put passwords or addresses of your servers there.
