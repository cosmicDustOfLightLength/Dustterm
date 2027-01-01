# Release notes

The newest version is at the top. Dustterm also shows the notes of a new version in **Settings → About → Updates**.

## 0.1.21

### Added

- "Show differences" in the question about files that the target already has. It shows the file in the target and the one to be transferred side by side, before you decide.

## 0.1.20

### Removed

- The step that renamed the files and folders of versions up to 0.1.18. An update straight from those versions keeps hosts, passwords and settings, but adds entries for the local shells and leaves the old folders behind. Passwords that version 0.1.16 set aside come back only with 0.1.17, 0.1.18 or 0.1.19, so start one of them first when they are missing.

## 0.1.19

### Added

- Files on routers and other devices without SFTP, such as OpenWrt with Dropbear. Dustterm notices that SFTP is missing and does the same with shell commands, so the file list, transfers, resuming and the editor work without installing anything on the router.

### Changed

- Files and folders with the name of the original program got the name of Dustterm: `.dustterm-recovery`, `.dustterm-migration`, `.dustterm-format.toml` and the temporary files of transfers. The first start renames those in the data folder; passwords, hosts and settings stay as they are, and interrupted transfers can still be resumed.

### Removed

- Copying the data of Kerminal at the first start. To bring that data along, start version 0.1.18 once before this one.

## 0.1.18

### Changed

- Buttons in the host list, questions, tabs, snippets, workflows, command history, recordings, server tools, SFTP and the file editor have icons, and so do the ones that appear after an error, such as "Retry" or "Read back".

### Fixed

- A group form left open on another page no longer blocks deleting and editing hosts and groups. Without changes it closes by itself; with changes it comes back, so you can save or cancel it.

## 0.1.17

### Fixed

- **Saved passwords and private keys were missing after the second start of version 0.1.16** ("Could not read the saved password or key"). The check of the data folder did not know the new key of the command history, took the key vault for damaged and set it aside in `.kerminal-recovery`. Nothing was deleted: this version brings the passwords back at its first start. Passwords that you saved again since then stay.

## 0.1.16

### Added

- A [privacy policy](https://github.com/cosmicDustOfLightLength/Dustterm/blob/master/PRIVACY.md): what Dustterm stores on your computer, and what it sends and where.

### Changed

- The bar above a terminal, with its title and buttons, has the colour of the selected host in the list.

### Fixed

- Files can be sent to disks without hard links, such as FAT on a USB stick in a router, and to SFTP servers without the extensions of OpenSSH. A refused transfer does not leave `.kerminal-…` files behind.
- SFTP transfers over a connection with a noticeable delay are many times faster: several parts of a file and several small files go at once. Files for a folder that already exists are no longer sent twice.
- One difficult file does not stop a whole folder any more. Symbolic links (when following them is off), special files, files without permission to read and names that the target does not allow are left out, and the transfer list shows them. A file that grows meanwhile, such as a log, is copied up to its size from the start.
- A file can replace one that is a symbolic link at the target: the link stays and the file behind it changes.
- Files sent over SFTP no longer have the year 1970 as the time of their last reading.

### Security

- On Linux and macOS only you can open the data folder of Dustterm. Until now other users of the same computer could read the command history and the list of hosts there, if they had access to your home directory. Passwords and keys were closed to them before.
- The command history is encrypted, the commands and the folders they ran in. Its key lies in the key vault, next to the saved passwords. With a master password or a security key, commands from before the last start can be read only while the vault is unlocked; new ones are saved all the same. The existing history is encrypted at the first use of the unlocked vault, and a deleted command is overwritten in the file.
- More commands with a password or a key in them stay out of the command history, for example `sshpass -p …`, `mysql -p…`, `curl -u name:…`, `TOKEN=…`, an address with a password, and the SIM card PIN in `AT+CPIN=…`.
- On Linux: newer libraries for D-Bus. In the older ones another program of the same computer could make Dustterm hang.

## 0.1.15

### Added

- **Notify about connected and disconnected ports** in **Settings → Serial ports**: a desktop notification for every serial port that is plugged in or unplugged. It is off by default.
- AT commands for a modem on a serial port among the ready-made commands (**Snippets**): SIM card, signal, network registration, APN, SMS and more. Search for "modem".
- Files for Linux: `.deb` for Ubuntu 24.04 and Debian 13, `.rpm` for Fedora 40, and newer. The `.AppImage` starts on other systems of the same age without installation. NixOS installs Dustterm from its configuration, see the README.

### Fixed

- The check whether a host is alive keeps its interval. Until now the time of a check, up to several seconds for a host that does not answer, was added to every interval.
- A host that does not answer no longer holds back the other connections: they open while Dustterm still waits for it. The message about a failed connection names the host.
- Notifications on Windows come from Dustterm itself and have its icon. Until now Windows took them for messages of Windows PowerShell, and did not show them when that program was unknown to it or its notifications were off.
- The window that asks before running a ready-made command shows its title in the language of the program.

## 0.1.14

If you still have 0.1.9 or older, download and start the `setup.exe` file by hand once; see 0.1.10 below.

### Added

- RX and TX lamps next to an Android phone, like next to a serial port. They blink while data passes in its open terminal. **Show the data rate** in the settings, under **Android**, adds the speed, and the blink time of the lamps can be set there too.
- **Custom** at the end of the app color schemes in **Settings → Appearance**: choose the colors of the program yourself, separately for the dark and the light theme. It begins as a copy of the palette you used until then.
- **Custom** also at the end of the terminal color schemes in **Settings → Terminal**: the background, the text, the cursor and the 16 colors that programs use.
- Choice of the interface font in **Settings → Appearance**.
- **Settings → About**: a switch for collecting the program logs and the number of days after which they are deleted.

### Changed

- Program logs are off by default. Log files older than 5 days are deleted; until now up to 8 were kept.
- **Settings saved** is a short bubble in the corner of the window instead of a line at the end of the page. Further changes keep the same bubble; they do not queue up.
- In Polish the snippets are called "Gotowe polecenia".
- The serial port controls are in two rows, first the speed and the view, then sending. Their buttons have icons, and so has the menu **More terminal actions**.

### Fixed

- The **tmux** panel works with tmux 3.4 and 3.5, for example on Debian 13: it showed "A tmux session row has missing fields".
- The field for hex data in the serial port controls can be typed into; before, the text went to the device as if typed in the terminal.
- Snippets with a field to fill in, such as **Ping** and **Docker logs**, work, and own ones can be saved with spaces in the braces, as in `ping {{ host }}`. Other text in braces, as in `docker ps --format '{{.Names}}'`, is kept as it is.
- Built-in snippets: five commands were listed twice, and **Find large files** and **HTTP request timing** can now be inserted into the prompt. The names of their fields are translated. The search finds them by their Polish names too.

### Removed

- The Command Palette with its button and its `Ctrl+Shift+P` shortcut. Quick Open (`Ctrl+P`) stays.

## 0.1.13

If you still have 0.1.9 or older, download and start the `setup.exe` file by hand once; see 0.1.10 below.

### Added

- Set the order of the host list with the mouse: drag a host or a local terminal above or below another one, also in another group, and drag a group by its name. A line shows where it will land. Pinned groups stay above the others.
- A small window icon in the upper right corner of the icon of a host, a serial port, a phone, a local terminal or a pinned container tells that it has an open tab. Choose another icon, or none, in the settings, under **Terminal**.

### Changed

- The shell of a new SSH host is started by the server, like a usual login; the extras of Dustterm can be chosen on the Terminal page of the host. Saved hosts keep what they have.
- The buttons of the terminal profiles in the settings have icons, and the one that loads the profiles again has a text.
- The dot next to a host is half as big.
- The groups of connected serial ports and of Android phones can be unpinned, like any other group: right-click the group. An unpinned one stands below the other groups.
- The dot next to a host is in the lower right corner of the icon. It is green when the host answers, red when it does not, and gray when **Check whether the host is alive** is off.
- The icon of a serial port no longer changes its colour; the dot tells its state: green when the device is connected, red when another program has the port, gray when the device is missing. On Windows it turns red after a connection that was refused, because looking for it in the background would disturb other programs.
- The dot of an Android phone that does not answer is red.

### Fixed

- A serial port that is already connected in a tab is never opened again, also when it is both among the connected ports and a saved host; the second attempt failed and turned its dot red. Its menu has **Show the open tab** instead of **Connect the serial terminal**.
- An SSH terminal shows both the message of the server and the last login, whichever start of the shell is chosen. The message was missing when the server started the shell, and the last login when Dustterm did.

## 0.1.12

If you still have 0.1.9 or older, download and start the `setup.exe` file by hand once; see 0.1.10 below.

### Fixed

- After closing a tab whose text size had been changed, the program reported a conflict of the saved workspace, and no other tab could be closed until it was started again.

## 0.1.11

If you still have 0.1.9 or older, download and start the `setup.exe` file by hand once; see 0.1.10 below.

### Added

- **Disconnect** in the menu under the right mouse button, in the terminal and on its tab. The text stays, and Enter connects again. A serial port is free for other programs meanwhile and is not connected again by itself.
- **Close tab** or **Close pane** in the menu of the terminal.
- **Filter lines** in the menu of a serial port. With a selected text also **Filter the selected text**, which shows only the lines with it.

### Changed

- **Settings → Appearance → Interface size** is a slider with marked sizes; the values between them can be chosen too.
- **Settings → Serial ports** shows how the RX and TX lamps blink with the chosen time.
- The menus of the terminal, of the filtered lines and of the tab, the list of groups in **Move to group**, and the buttons of the question about pasting several lines, have icons.
- Ctrl with the mouse wheel changes the size of the text only in the tab in front. The size of every tab is remembered when **Open the last tabs at start** is on.

### Removed

- The import of terminal themes from files. Themes imported earlier stay.

### Fixed

- The server information panel works also when a network disk of the server does not answer, for example an NFS or CIFS storage of Proxmox that is switched off. The panel then shows the local disks and everything else.
- **Close the tab after logging out of SSH** works also for Ctrl+D or `exit` within the first two seconds of a session.
- **Settings → Appearance → Workbench background → Fit image** shows the whole picture also when it is taller than the window.
- Ctrl with the mouse wheel changes the size of the text also while the lines of a serial port are filtered.

## 0.1.10

**This one time, download and start the `setup.exe` file by hand.** It removes the older version, for which Windows asks the administrator once. The update button of older versions cannot do it. Your hosts, passwords and settings stay, and later updates work with the button again.

### Added

- An installer as an `.exe` file, in English and Polish, next to the `.msi`.

### Changed

- The installer needs no administrator any more. Dustterm is installed for your account only, in `%LOCALAPPDATA%\Programs\Dustterm`.

### Fixed

- **Settings → Appearance → Window opacity** works again: the desktop shows through the window. It stopped working after an update of the interface library.
- Settings are saved also when an antivirus or the search index of Windows holds the file for a moment. If saving fails after all, **Read back** no longer leaves the settings locked: they can be changed and saved again.

## 0.1.9

### Added

- **Start of the shell** on the Terminal page of an SSH host: with the extras of Dustterm, as before, or by the server, like a usual login.
- **Settings → Terminal → Close the tab after logging out of SSH**, off by default: `exit` closes the tab too.

### Changed

- More buttons have icons: in the host window, the profiles, the updates and the questions about unsaved changes.
- The buttons **Set as default**, **Show all** and **Restore defaults** in the settings have a border like the others.

## 0.1.8

### Changed

- **Settings → Terminal** explains what the OSC 52 switch allows.
- The buttons of the key vault and the one that retries a tab have icons.
- The check whether a host is alive is now **off by default** and set for each host: by ping, by port or both, every 10 seconds to every hour. Turn it on in the host editor for the hosts you want to watch.
- Clearer names in the host editor: **Local host** and **Serial port** are translated, and the second page of a serial port is now **Transmission**.

### Fixed

- The welcome message of a server (`/etc/motd`) is shown again after signing in with SSH, also on Alpine Linux. As in other programs, `~/.hushlogin` on the server turns it off.

## 0.1.7

### Fixed

- The server information panel works on OpenWrt and other systems with BusyBox: load, memory, disks, network, processes, the name of the system and the model of the router. A part that a server cannot give no longer empties the whole panel.
- The container panel tells why the list is empty: Docker is not installed, not running, or your user may not use it, and what to do then. Before it said only that the command had exited.

### Added

- **Icons of groups.** Choose one when you create or edit a group in the host list; it stands before the name. The groups of serial ports and Android phones have icons too; change their icon and name in **Settings → Serial ports** and **Settings → Android**.
- The README tells what the server and container panels do on a server and links to the script of the first one.

### Changed

- **Settings → Data & key** is now **Key vault**: master password, security key, vault key and backup. The buttons that open the settings folder and the logs moved to **About → Program files**.

## 0.1.6

### Added

- **Padlock in the toolbar** when a master password or a security key protects the key vault. Gray and closed means locked, green and open means unlocked. A click locks or unlocks the vault, and the tooltip tells how much time is left. Move or hide it like any other button, in **Settings → Toolbar** or by dragging.

### Changed

- The lamp of a serial port now stands before its letters: lamp RX | lamp TX, and with the data rate lamp RX: 5KB/s | lamp TX: 5KB/s.

## 0.1.5

### Added

- **You choose when the key vault (saved passwords and private keys) locks again:** after 15 or 30 minutes, 1, 4, 8 or 12 hours without use, or when Dustterm closes. It is in **Settings → Data & key** when a master password or a security key is on.
- On Windows the vault can also lock together with the screen and when the computer goes to sleep. Off by default.
- **Settings → Android** has a button that opens the folder of the `adb` in use.

### Changed

- The vault now locks after 1 hour without use instead of 15 minutes.
- The serial controls (speed, hex, DTR, RTS) open with an icon in the header of the terminal, which stays lit while they are open. The extra row with the old button is gone.

## 0.1.4

### Added

- **Master password for saved passwords and keys.** Turn it on in **Settings → Data & key**. The key file next to the vault disappears, so a copied data folder is not enough to read the passwords. The first connection that needs a saved password asks for it, and 15 minutes without use lock the vault again. You also get a recovery code. Off by default; the security key stays as the other option.
- The open vault key is kept out of the Windows page file and out of crash reports.
- **Start without the last tabs** and **an X button that closes the program** instead of hiding it in the tray. Both are switches in **Settings → Terminal**; without a change everything works as before.

## 0.1.3

### Added

- **Android phones in the host list.** Phones that `adb` sees, over USB or Wi-Fi, appear by themselves; double-click one to open `adb shell`. Off by default: **Settings → Android**. Dustterm does not contain `adb`; it uses yours from `PATH`, from its own folder, from Android Studio or from the path you choose.

### Fixed

- The RX and TX lamps are level with their letters on Windows.

## 0.1.2

### Added

- **Your own icon for a host.** Pick it while editing a host; the list has about 1800 icons and a search field that understands English and Polish words. The icon is saved with the host and shown in the host list and on the tab.
- **Selecting and copying in the serial line filter.** Select filtered lines with the mouse (double click takes a word, triple click a line) and copy them with `Ctrl+Shift+C`, `Ctrl+C` or the right-click menu. While something is selected, new lines wait below.
- **Data rate next to the RX and TX lamps.** Shows how fast data passes through an open serial port. Off by default: **Settings → Serial ports → Show the data rate**. Make the host list wider if the numbers do not fit.
- These release notes.

### Changed

- **Messages in the lower right corner have a colour and an icon:** red for errors, yellow for warnings, green for finished actions and blue for information.
- **The filter field changes its colour while the filter works,** and turns yellow when no line has the phrase.

### Fixed

- Missing Polish translations of messages about connections, passwords, keys and serial ports.

## 0.1.1

### Added

- Tabs show the icon of their connection before the name.

## 0.1.0

The first version of Dustterm, based on [Kerminal](https://github.com/kongweiguang/Kerminal) 0.4.27.

### Added

- Polish interface next to the English one.
- Connected serial ports as a group in the host list, with a remembered speed for every port, speed changes in an open session and automatic reconnecting.
- RX and TX lamps of serial ports, with an adjustable blink time.
- A line filter for serial ports that shows only the lines with a phrase.
- The icon of a serial port tells whether the device is connected.
- Updates from GitHub releases, installed only when their signature is right.
- Optional security key (FIDO2, for example a YubiKey) for saved passwords on Windows.
- Windows installer and portable version.

### Changed

- New name, icon and data folder.
- The server key is checked before a password is sent.
- `Ctrl+Shift+X` clears the terminal with its history; menus show the shortcut.
- A serial port can be open in one pane only, so its pane cannot be split.

### Fixed

- Serial logs that end lines with a line feed only no longer look like stairs.
- Closing a serial connection while data keeps coming.

### Removed

- Weak SSH methods; the README has the list.
- AI agents, MCP, plugins, settings sync, RDP, ZMODEM, jump hosts and proxies.
