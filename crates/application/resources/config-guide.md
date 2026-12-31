# Dustterm configuration files

Settings and the lists you maintain live in the Dustterm configuration folder, `~/.dustterm` by default. `DUSTTERM_CONFIG_ROOT` points a development run to a separate folder. Before you edit, check the file, its schema and what it refers to; do not guess fields from the file name.

## Files and how they relate

| Path | Purpose |
| --- | --- |
| `settings.toml` | Interface, terminal and tool preferences. Unknown fields and comments are kept. |
| `profiles/<id>.toml` | Start templates for local terminals and the default one. They have no groups; `id` must equal the file name without extension. |
| `hosts/groups.toml` | Group names and order. Local and remote hosts refer to a group `id` in `group_id`. |
| `hosts/<id>.toml` | Local hosts and SSH, SFTP, Telnet or serial connections. The current schema is 3 and `protocol` is required. |
| `snippets/<id>.toml` | Reusable single commands with variables and a scope. |
| `workflows/<id>.toml` | Ordered multi-step commands. Step IDs are unique within the file and `sort_order` must increase. |
| `workspace/session.json` | Tabs, panes and layout to restore. Managed by the application; back it up before editing. |
| `data/command.sqlite` | Command history and index. Managed by the application; do not replace or edit it. |
| `data/port-forwards/definitions.json` | Port forward definitions, schema 1. Managed by the application; no PIDs, listeners or autostart state. |
| `data/transfer-recovery.json` | Transfer recovery records, `schemaVersion` 1. Managed by the application; not a list of jobs to replay, do not edit states or ownership. |
| `secrets/vault.toml` | Encrypted credentials, maintained by the credential screens. |
| `secrets/vault-key.toml` | The key of the vault; encrypted once a master password or a security key is turned on. Never copy it into chats or logs. A backup needs it together with `secrets/vault.toml`. |

Plain TOML files use `schema_version = 1`; `hosts/*.toml` use `schema_version = 3` and an explicit `protocol`. If the schema does not match or a field is damaged, the application keeps the original and enters read-only recovery; the validator does not migrate or repair files. Host formats older than 0.4 are converted once by the migration; ordinary reads do not guess old fields or fill in defaults.

## Settings

`themeMode` and `interfaceDensity` are top-level. Interface colours, language, the background switch, fit, image path and opacity and the window backdrop (`windowBackdrop`) are in `[appearance]`. `windowOpacity` is `35`–`100`. Below `100` the window is composited with transparency and `windowBackdrop` chooses `blurred` (default) or `transparent`; at `100` the window is always opaque. `[terminal]` holds the font, cursor, palette and scrollback. Unknown extension keys are kept as written.

`[appearance].interfaceLanguage` is `system` (default), `enUs` or `plPl`. `system` follows the language of the operating system: Polish on Polish systems, English on all others.

`[serialPorts].showGroup` adds a group with the connected serial ports to the host list; it is off by default. `groupName` changes its name (empty: the usual one) and `groupIcon` is the name of a Lucide icon before it (empty: none). `groupPinned` (on by default) keeps it above the other groups; when it is off, the group is below them. The ports are never saved as hosts. `autoReconnect` (on by default) connects an open tab again when its device comes back. `defaultSpeed` (300–4000000, 115200 by default) is used for a port without its own speed, `lampBlink` (10–1000, 20 by default) is how many milliseconds an RX or TX lamp stays lit, `showDataRate` (off by default) shows the current RX and TX data rate of an open port in the host list, `notifyChanges` (off by default) shows a desktop notification for every port that is plugged in or unplugged, and `[serialPorts.speeds]` holds the speeds you chose, for example `COM16 = 9600`.

`[appearance.customColors.dark]` and `[appearance.customColors.light]` hold the colours of the `custom` scheme as `#RRGGBB`: `background`, `sidebar`, `panel`, `foreground`, `muted`, `accent`, `primary` (buttons) and `border`. A colour that is missing or wrong is taken from `dustterm`.

`[android].showDevices` adds a group with the phones that `adb` sees; it is off by default. `groupName`, `groupIcon`, `groupPinned`, `lampBlink` and `showDataRate` work as for serial ports. `adbPath` is the `adb` file or its folder. When it is empty, Dustterm looks in its own folder, in `PATH`, in `ANDROID_HOME` and in the Android Studio folder.

`[hostList].order` keeps the order of the host list that you set by dragging: ids of groups, hosts and local terminals. Entries that are not listed come after them, by name.

`[startup].restoreTabs` (on by default) opens the tabs of the last run at start; when it is off, open tabs are not saved. `closeToTray` (on by default) makes the X button hide the window in the tray; when it is off, the X button ends the program.

`[vault].lockAfterMinutes` (60 by default) is the time without use after which a vault with a master password or a security key locks itself; 0 keeps it open until Dustterm closes. `lockWithScreen` (off by default, Windows only) also locks it with the screen and before sleep.

`[updates].checkAutomatically` (on by default) lets an installed or portable Dustterm ask GitHub once a day for a newer release. The folder `updates` holds the last answer and a downloaded update; it can be deleted.

`[programLog].enabled` (off by default) writes the log of Dustterm itself to `logs/dustterm.<date>.log`; it helps to find a fault. `keepDays` (5 by default, 1–365) is the age in days after which these files are deleted, also while the log is off. A crash is always written to `logs/crash.log`, which is deleted by the same rule. Recordings of terminals in `logs/sessions` are not touched.

`[appearance].interfaceScale` is the size of the whole interface in percent, 80–200, 100 by default. The terminal font is not affected; it has its own `fontSize`.

`[appearance].fontFamily` is the name of the interface font, exactly as the system shows it, for example `"Verdana"`. Empty (default) is the font of the system, which is also used when the named font is not installed. The terminal has its own `[terminal].fontFamily`.

`[appearance].colorScheme` is the interface colour scheme: `dustterm` (default), `jetbrains`, `fleet`, `xcode`, `claude`, `vscode` or `custom`; any other value is invalid. Each scheme has a light and a dark version, and `themeMode` is `dark`, `light` or `system`. The terminal has its own `[terminal].colorScheme` and uses its light or dark palette to match the interface; changing the interface scheme does not change the terminal theme. The old `lightColorScheme` and `darkColorScheme` fields stay for compatibility and are updated when you choose a terminal theme. An old configuration without `colorScheme` takes the old theme that matches the current window brightness; reading changes only the state in memory, and the next settings change saves it. A missing interface scheme uses the default and reading never rewrites the file.

The terminal `colorScheme` is `dustterm`, `tokyoNight`, `solarized`, `github`, `catppuccin`, `dracula`, `nord`, `gruvbox` or `oneDark`. `fontFamily` is a system font family or, as in older versions, a comma-separated list; the first installed font is used, otherwise the built-in fallback. `fontSize` is a whole number 10–24, `lineHeight` 1.0–1.8 and `scrollback` 1000–50000 lines; the validator rejects values outside these ranges.

Further terminal fields: `bellMode` is `none` (default), `visual`, `sound` or `notification`; `backgroundCommandNotifySeconds` defaults to 10, range 0–3600, 0 turns it off; `osc52ClipboardWrite`, `confirmMultilinePaste` and `fontLigatures` default to `true`; `fontFallbacks` is empty by default and holds at most 8 names of 1–128 characters without control characters; `minimumContrast` defaults to 1.0, range 1.0–21.0.

`customColorSchemes` holds at most 32 schemes, each with a unique, non-empty `id`, a `name`, `foreground`, `background`, `cursor` and an `ansi` array of 16 colours, all as `#RRGGBB`. The optional `customColorSchemeId` must refer to one of them; empty or missing means none, otherwise it wins when the terminal is drawn. The `triggerAction` of a keyword rule is `none` (default), `notify` or `tabBadge`.

`cursorStyle` is `block`, `bar` or `underline`; `cursorBlink` controls blinking. `rightClickBehavior` is `none`, `paste` or `menu`. `selectionCopy`, `showTabNumbers`, `confirmCloseTab` and `autoReconnect` control copy on select, tab numbers, close confirmation and automatic reconnect. `macOptionIsMeta` applies only to macOS. With `reuseHostTab` (off by default) a double-click on a host shows its open tab instead of opening another one. `openTabIcon` is the name of a Lucide icon on the rows of the host list that have an open tab, `app-window` by default (empty: none). With `closeTabOnLogout` (off by default) `exit` in an SSH session closes its tab, or only its pane in a split tab. The old `showCommandBlockRail` field stays for compatibility and is no longer in the settings.

`[terminal.inlineSuggestion]` controls command suggestions. `enabled` defaults to `true`; `presentation` is `off`, `inline` or `inlineAndMenu` (default). Turning the main switch off sets `off`, and choosing `off` turns the switch off. `acceptKey` is `rightArrow` (default) or `disabled`; `partialAccept` defaults to `true` and lets Alt+Right accept one part. `menuShortcut` is `ctrlSpace`; Ctrl+Space and Alt+/ open the menu. `tabOpensMenu` defaults to `false`. Enter or a click in the menu only fills in the text and never runs it. Suggestions need a shell that reports its editing state; other sessions keep plain terminal input.

In `[terminal.inlineSuggestion.providers]`, `history`, `remotePath`, `remoteCommand`, `git` and `spec` default to `true`. They switch sources and store no suggestions or commands. `remoteRefresh` is `safe` (default) or `off`; `remoteProbeEnabled` defaults to `true` and follows `remoteRefresh`. It affects only remote sources, not local history. `auditRetentionDays` defaults to `30` and `feedbackRetentionDays` to `365`, both 1–3650 days. History and feedback stay in the application's database.

Local sessions also use local directories and PATH commands; Git follows the `git` switch. `remotePath`, `remoteCommand` and the remote probe apply only to SSH. Suggestions that depend on a directory use the one the shell reports and are skipped when it is unknown. PATH is the one the application inherited at start, so later changes, functions and aliases in the shell are not included. Local history is shared by local sessions; SSH history only within the same saved host ID.

`[workbenchLayout]` holds the layout you chose: `hostSidebarCollapsed` defaults to `false`; `hostSidebarWidth` to `220`, range `168`–`360`; `dockPanelWidths` is empty by default, the attached tools on the right share a content width of `360`, and an explicit width is `130`–`1360`; `topPanelHeight` and `bottomPanelHeight` default to `240`, range `180`–`4000`.

These are logical pixels without the `4px` resize handle. If the window is too small the sizes are reduced temporarily and never written back. A missing table or field uses the default and does not change `schema_version = 1`.

`toolRail.order` is the order of the 4 built-in actions (`toggleHostSidebar`, `sftpWorkbench`, `settings`, `createHost`) and the 7 built-in tools (`sftp`, `snippets`, `tmux`, `ports`, `system`, `logs`, `containers`). `toolRail.hidden` lists hidden items and is empty by default; all tools may be hidden. `toolRail.zones` places each icon in `topLeft`, `topRight`, `leftBottom`, `leftBottomRight`, `rightMain` or `rightBottom`. By default `toggleHostSidebar` is in `topLeft`, `sftpWorkbench` in `topRight`, `settings` in `leftBottom`, `createHost` in `leftBottomRight`, `logs` in `rightBottom` and all other tools in `rightMain`. `toggleHostSidebar` cannot be in `leftBottom` or `leftBottomRight`, because it would disappear with the sidebar; it is moved back to `topLeft`. The old `toolRail.bottom` is still read: tools without a zone go to `rightBottom`, and the field is not written again. `toolRail.panelPlacements` says where each tool opens: `attached` (default) next to the right rail, `left`, `top`, `bottom` or `center` as a floating window. Order, visibility, zone and placement are independent.

The seven tool IDs are `sftp`, `snippets`, `tmux`, `ports`, `system`, `logs` and `containers`. An old `context` value is read and kept but not shown. Missing items are added in the default order, zone and placement. An unknown ID, for example of an old extension, is ignored.

`dockPanelWidths` uses the same tool IDs for widths you dragged. The attached tools share one content width of `360` by default. If an old configuration has several widths, the one of the current attached tool wins, otherwise the largest one except `context`. Dragging writes the same width for every tool on the right, and dragging back to the default removes it. The `center` window has its own layout. Reading does not rewrite old files.

`keybindings` is an array of shortcuts; each `action` appears once. `action` is an identifier the application already provides; unknown actions are kept but do nothing. `label` and `description` are texts for the interface, `scope` is `global`, `terminal` or `workspace`, and `editable` allows editing in the settings.

`binding` is the general shortcut; an empty `windowsBinding` or `macBinding` falls back to it. A missing `linuxBinding` uses `windowsBinding`, then `binding`; an empty text turns the Linux shortcut off. Each action has one effective shortcut per platform.

The built-in `terminal.paste` works only in the terminal: `Ctrl+V` on Windows, `Ctrl+Shift+V` on Linux and `Cmd+V` on macOS. Its general `binding` is empty on purpose, so clearing one platform does not inherit another platform's keys. The one-time migration of an old, non-empty shortcut list adds only the missing exit and paste actions; existing rows and an explicit `keybindings = []` stay as they are. If a row already uses the default paste shortcut of a platform, only the new paste row is left empty there. Ordinary reads and saves do not restore missing actions; the settings screen has a button that restores them and keeps your own rows.

While recording a shortcut, Tab and Shift+Tab still move the focus. Cmd+C on macOS and Ctrl+C and Ctrl+Shift+C everywhere belong to terminal copy and interrupt and cannot be used in the `terminal` scope; in other scopes a note explains the priority. `Ctrl+Insert` and `Shift+Insert` on Windows and Linux and `Ctrl+Shift+V` on Windows can be used in the `terminal` scope. A configured shortcut, also one with several strokes, wins. Without one, `Ctrl+Insert` copies the selection and the others paste. Clearing the `terminal.paste` shortcut keeps these standard keys. Each platform is checked with its effective shortcuts.

<!-- example:settings -->
```toml
schema_version = 1
themeMode = "system"
interfaceDensity = "compact"
keybindings = [{ action = "terminal.paste", label = "Paste into terminal", description = "", binding = "", windowsBinding = "Ctrl+V", linuxBinding = "Ctrl+Shift+V", macBinding = "Cmd+V", scope = "terminal", editable = true }]

[appearance]
colorScheme = "dustterm"
interfaceLanguage = "system"
interfaceScale = 100
fontFamily = ""
backgroundEnabled = false
backgroundFit = "cover"
backgroundImagePath = ""
backgroundOpacity = 100
windowOpacity = 100
windowBackdrop = "blurred"

[terminal]
fontFamily = "Cascadia Code"
fontSize = 15
lineHeight = 1.35
scrollback = 5000
cursorStyle = "block"
cursorBlink = true
colorScheme = "dustterm"
selectionCopy = false

[workbenchLayout]
hostSidebarCollapsed = false
hostSidebarWidth = 220
dockPanelWidths = {}
topPanelHeight = 240
bottomPanelHeight = 240

[toolRail]
order = ["toggleHostSidebar", "sftpWorkbench", "settings", "createHost", "sftp", "snippets", "tmux", "ports", "system", "logs", "containers"]
hidden = []

[toolRail.zones]
toggleHostSidebar = "topLeft"
sftpWorkbench = "topRight"
settings = "leftBottom"
createHost = "leftBottomRight"
sftp = "rightMain"
snippets = "rightMain"
tmux = "rightMain"
ports = "rightMain"
system = "rightMain"
logs = "rightBottom"
containers = "rightMain"

[toolRail.panelPlacements]
sftp = "attached"
snippets = "attached"
tmux = "attached"
ports = "attached"
system = "attached"
logs = "attached"
containers = "attached"
```

## Profile

`id`, `name`, `shell`, `is_default`, `sort_order`, `created_at` and `updated_at` are required. `shell` is the shell program on this computer, `args` its arguments, `cwd` an optional working directory and `env` environment changes; missing `args` and `env` are empty. `is_default` marks the profile for new local sessions, `sort_order` the list order, and the timestamps are kept as text. Profiles have no group and do not accept `sidebar_group_id`. `env` is stored in the profile file, so do not put credentials in it.

A new configuration folder gets standard profiles for the shells found on the system, with the system default shell as the default; if none is found, none is created. An existing or migrated folder without profiles is not filled in later.

The settings screen manages profiles as templates. Choosing one while adding a host copies its start settings into a local host. The saved host appears in the sidebar and has its own settings and group; later changes to the template do not affect it.

<!-- example:profile -->
```toml
schema_version = 1
id = "work"
name = "Work shell"
shell = "<installed-shell-executable>"
args = []
cwd = "<optional-working-directory>"
env = { PROJECT_MODE = "work" }
is_default = true
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"
```

Replace the program, directory and timestamps with real values. Create, update and delete profiles in the settings; change the default with one profile action instead of editing `is_default` in several files.

## Hosts and groups

A group has `id`, `name`, `sort_order` and timestamps; `group_id` of a host must refer to an existing group. Every host needs `id`, `name`, `protocol`, `sort_order` and timestamps; remote hosts also need `auth_type`. The optional `note` of a remote host has at most 4096 characters and may contain line breaks and tabs but no other control characters; a blank note is not saved. The optional `icon` is the name of a [Lucide](https://lucide.dev/icons) icon such as `router`; without it, or with an unknown name, the icon of the connection type is shown. SSH, SFTP and Telnet also need `host`, `port` and `username`; a serial host uses one `[serial]` table for the device and line settings and no network endpoint. `tags` are only your labels: they do not choose the protocol and cannot hold serial settings. Credentials are stored only in the encrypted vault; the host file holds references such as `secret_ref` and `key_passphrase_ref`.

`auth_type` is `"agent"`, `"password"`, `"key"` or `"none"`. SSH and SFTP support all four; Telnet and serial only `"agent"`. `auth_type = "none"` means sign-in without authentication, only for SSH and SFTP, and does not read the local SSH Agent: it tries no authentication first and, only if the server offers passwords, one empty password. Such a host cannot have `credential_ref`, `secret_ref` or `key_passphrase_ref`. `"agent"` takes no references; `"password"` uses only `secret_ref`; only `"key"` uses `credential_ref` (the private key path), `secret_ref` and `key_passphrase_ref`. A missing reference means the credential is not set yet, not that there is no authentication.

A local host uses `protocol = "local"` and the `[local]` table: `shell` and `args` are the program and its arguments, `cwd` an optional working directory. Its environment variables are encrypted in the vault and `environment_ref` holds only the reference bound to this host; leave it out when there are none. Do not write `env`, `environment` or remote endpoint fields, and do not invent a reference. `migration_origin` is managed by the application and prevents importing old data twice.

<!-- example:local-host -->
```toml
schema_version = 3
id = "local-work"
name = "Work terminal"
protocol = "local"
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"

[local]
shell = "<installed-shell-executable>"
args = []
```

SSH and SFTP options use snake_case. In `[ssh_options.terminal]`, `connect_timeout_seconds` is 1–600 (default 30) and `keepalive_seconds` 0–600 (default 30, 0 turns it off); `term` is a terminal type of at most 128 bytes without spaces or control characters, `xterm-256color` by default; `working_directory` is the default directory and must not be empty or contain control characters. A directory given at start or restored from a session wins over it. `shell_integration` defaults to `true`; with `false` the server starts the shell itself, always in the home directory; new hosts are saved with `false`. `forward_agent` defaults to `false`. `host_key_policy` is `autoTrust` (default) or `strict`. Dustterm remembers the host key at the first connection and checks it at every later one. If the key changed, it stops and asks whether to connect. `strict` also asks at the first connection to an unknown host.

In `[ssh_options.sftp]`, `enabled` defaults to true and controls only the file features of SSH hosts; `protocol = "sftp"` always has them, and an old `enabled = false` there is corrected at the next save. The optional `local_start_directory` must be an absolute path on this platform; `remote_start_directory` is a normalised remote path. `preserve_mtime` defaults to true and `follow_source_symlinks` to false. A missing `concurrency` uses the global limit per host; otherwise it is 1–8 and the global total still applies. Turning SFTP off on an SSH host refuses only new file actions; it does not close the terminal or stop running transfers. The link option follows links only in the source and checks range, loops and broken links; writing and deleting in the target never follow links.

Old camelCase fields are converted only by the one-time migration and are not read as aliases.

<!-- example:groups -->
```toml
schema_version = 1

[[groups]]
id = "ops"
name = "Operations"
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"
```

<!-- example:host -->
```toml
schema_version = 3
protocol = "ssh"
id = "build-host"
name = "Build host"
host = "build.example.invalid"
port = 22
username = "deploy"
auth_type = "password"
group_id = "ops"
secret_ref = "credential:kerminal:ssh:build-host:target:password:v1"
note = "Maintained by the release team.\nCheck the maintenance window before changes."
tags = ["build"]
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"

[ssh_options.terminal]
connect_timeout_seconds = 30
keepalive_seconds = 30
forward_agent = false
host_key_policy = "autoTrust"
term = "xterm-256color"
working_directory = "/srv/work"

[ssh_options.sftp]
enabled = true
remote_start_directory = "/srv/work"
preserve_mtime = true
follow_source_symlinks = false
concurrency = 2
```

A serial host has no `host`, `port` or `username`; the device path is only in `serial.device`. All serial settings are required: `data_bits` is 5–8, `stop_bits` 1 or 2, `parity` `none`, `even` or `odd`, and `flow_control` `none`, `xonxoff` or `rtscts`. `tags` cannot contain the reserved keys `serial`, `serial-port`, `serial-baud`, `serial-data-bits`, `serial-stop-bits`, `serial-parity` or `serial-flow`.

<!-- example:serial-host -->
```toml
schema_version = 3
protocol = "serial"
id = "console"
name = "Device console"
auth_type = "agent"
note = "Lab device console"
tags = ["lab"]
sort_order = 20
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"

[serial]
device = "COM7"
baud_rate = 115200
data_bits = 8
stop_bits = 1
parity = "none"
flow_control = "none"
```

The reference in the host example has the form `credential:kerminal:<kind>:<host-id>:<scope>:<material>:v1`, here with `kind=ssh`, `scope=target` and `material=password`. It only shows the format: the entry does not exist in the vault and cannot be used to connect. Saving a credential creates the real reference for the host ID. Never write a `password`, `credential_secret`, `inline_private_key`, `private_key` or `key_passphrase` value.

A host without authentication has no credential reference:

<!-- example:no-auth-host -->
```toml
schema_version = 3
protocol = "sftp"
id = "anonymous-sftp"
name = "Anonymous SFTP"
host = "files.example.invalid"
port = 22
username = "anonymous"
auth_type = "none"
sort_order = 30
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"
```

## Snippet

`id` must equal the file name; `title` is the name in the list, `command` the command to insert or run, and `scope` is `any`, `local` or `ssh`. `tags` and `category` organise, `risk` describes the risk, `default_action` chooses insert or run, and `sort_order` the order. `variables` and `context_bindings` are optional; each variable needs `name`, `label`, `kind` and `render_strategy`, and every placeholder needs a variable. A sensitive variable cannot have a default or suggestions; its value is entered when it runs and never written to the file.

<!-- example:snippet -->
```toml
schema_version = 1
id = "inspect-host"
title = "Inspect host"
command = "hostname && uptime"
description = "Read basic host status"
tags = ["inspect"]
scope = "ssh"
category = "diagnostics"
risk = "inspect"
default_action = "insert"
variables = []
context_bindings = []
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"
```

## Workflow

`title`, `scope`, `sort_order` and the timestamps describe the whole workflow; `[[steps]]` run in increasing `sort_order`. Each step has a unique `id`, a `title` and a `command`; its `scope` can be narrower, and `requires_confirmation` shows a warning in the interface.

<!-- example:workflow -->
```toml
schema_version = 1
id = "inspect-release"
title = "Inspect release host"
description = "Run read-only checks in order"
tags = ["inspect"]
scope = "ssh"
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"

[[steps]]
id = "hostname"
title = "Show hostname"
command = "hostname"
scope = "ssh"
requires_confirmation = false
sort_order = 10
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"

[[steps]]
id = "uptime"
title = "Show uptime"
command = "uptime"
scope = "ssh"
requires_confirmation = false
sort_order = 20
created_at = "<preserve-existing-timestamp>"
updated_at = "<preserve-existing-timestamp>"
```

## Rules for changes and secrets

- Change only the files and fields you need; keep the schema, comments, unknown fields, timestamps and order. The application checks the file revision before it writes.
- A file ID uses ASCII letters, digits, dots, underscores or hyphens and is not `.` or `..`. A host ID cannot be the reserved name `groups`, and the file name must match the `id` in the file.
- `groups[].id` in `hosts/groups.toml` must be unique. A `group_id` of a local or remote host must refer to an existing group; profiles have no group. `__ungrouped__` exists only at runtime and is not written to files.
- Do not edit `secrets/` by hand. `vault-key.toml`, key backups, `.storage-transactions/`, the vault journal, SQLite files, logs and `.storage.lock` belong to this computer. To make a backup, close Dustterm and copy the whole folder.
- Do not edit `workspace/session.json`, `data/command.sqlite` or `secrets/` without a reason.

## Checking

After a change run `dustterm --validate-config <configuration-folder>`. It only reads and does not repair, format or overwrite files. Fix the reported path, line, column and key, then run it again.

You edit the configuration files yourself or in the settings screen of the application.
