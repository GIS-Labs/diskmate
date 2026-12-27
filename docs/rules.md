# Rule file format

Each rule describes one kind of space user on the C: drive: where it lives,
what it is, how risky it is to remove, and what diskmate can do about it.
Rules live in the `rules/` directory, one rule per `*.toml` file.
Subdirectories are allowed (e.g. `rules/dev/npm-cache.toml`).

The rule engine is in `crates/rules`.

## Example

```toml
[rule]
id = "npm-cache"
group = "dev"
risk = "safe"            # safe / confirm / migrate / forbidden
action = { type = "command", run = "npm cache clean --force" }
paths = ["%LOCALAPPDATA%/npm-cache"]
detect = { command = "npm" }

[rule.name]
zh = "npm 缓存"
en = "npm cache"

[rule.explain]
zh = "npm 下载过的包副本，删除后需要时会重新下载。"
en = "Copies of downloaded npm packages; re-downloaded when needed."
```

## Fields

Everything sits under `[rule]`. Unknown fields are an error, so typos are
caught instead of silently ignored.

| Field | Required | Meaning |
| --- | --- | --- |
| `id` | yes | Unique id. Lower-case letters, digits and `-`, e.g. `npm-cache`. |
| `group` | yes | Category, same character set as `id`. Use `system`, `browser`, `chat`, `personal` or `dev`. |
| `risk` | yes | `safe`, `confirm`, `migrate` or `forbidden`, see below. |
| `action` | no | What diskmate does, see below. Omitted means `none`. |
| `paths` | yes | One or more path patterns, see below. |
| `detect` | no | Conditions for showing the rule, see below. |
| `min_size` | no | List only files of at least this size, e.g. `"1GB"`. See [File filters](#file-filters). |
| `older_than_days` | no | List only files not modified for at least this many days. See [File filters](#file-filters). |
| `estimate` | no | How the space the action frees is estimated: `size` (default), `after-action` or `component-store`. See [`estimate`](#estimate). |
| `delete` | no | How action `delete` deletes: `recycle` (default) or `permanent`. See [`delete`](#delete). |
| `admin` | no | `true` when the action needs administrator rights. See [`admin`](#admin). |
| `name.zh`, `name.en` | yes | Short name in Chinese and English. |
| `explain.zh`, `explain.en` | yes | What it is, what happens if it is removed, whether it can be recovered. |

### `risk`

| Value | Meaning |
| --- | --- |
| `safe` | Can be cleaned without asking; it is regenerated when needed. |
| `confirm` | Can be cleaned, but the user should look first. |
| `migrate` | Should be moved to another drive rather than deleted. |
| `forbidden` | Must never be touched. diskmate shows its size only. |

### `action`

An inline table with a `type`:

| `type` | Extra fields | Meaning |
| --- | --- | --- |
| `none` | | Nothing to run; the explanation tells the user what to do. |
| `delete` | | Delete the matched paths: to the Recycle Bin, or directly with `delete = "permanent"`. |
| `command` | `run` (required), `timeout_secs` (optional, > 0) | Run a command, e.g. `npm cache clean --force`. |
| `migrate` | | Move to another drive and leave a directory junction. |
| `compact-vdisk` | | Compact a virtual disk (Docker Desktop, WSL). |

A `forbidden` rule must not have an action (omit it or use `none`).

### `paths`

A list of absolute path patterns. Both `/` and `\` work as separators. In
TOML, write Windows paths in single quotes (`'C:\Windows\Temp'`) or use `/`,
because `\` starts an escape inside double quotes.

A pattern must start with a drive (`C:/`), a UNC prefix (`\\server`) or an
environment variable. `..` is not allowed.

**Environment variables** are written `%NAME%`, case-insensitive. Any
variable of the running process can be used; the common ones are:

| Variable | Typical value |
| --- | --- |
| `%USERPROFILE%` | `C:\Users\<name>` |
| `%LOCALAPPDATA%` | `C:\Users\<name>\AppData\Local` |
| `%APPDATA%` | `C:\Users\<name>\AppData\Roaming` |
| `%TEMP%`, `%TMP%` | `C:\Users\<name>\AppData\Local\Temp` |
| `%WINDIR%`, `%SYSTEMROOT%` | `C:\Windows` |
| `%SYSTEMDRIVE%` | `C:` |
| `%PROGRAMDATA%` | `C:\ProgramData` |
| `%PROGRAMFILES%` | `C:\Program Files` |
| `%PROGRAMFILES(X86)%` | `C:\Program Files (x86)` |

If a variable is not set (or is empty), that pattern matches nothing.
Wildcard characters inside a variable's value are taken literally.

**Wildcards** are matched case-insensitively:

| Wildcard | Matches |
| --- | --- |
| `*` | Any characters within one path component, e.g. `%TEMP%/*` |
| `?` | One character |
| `**` | Any number of directories, e.g. `%USERPROFILE%/**/node_modules` |
| `[abc]`, `[!abc]` | One character from (or not from) the set |

Use `%TEMP%/*` to mean "everything inside the folder" and `%TEMP%` to mean
"the folder itself". Only paths that exist are matched. When one matched
path lies inside another of the same rule, only the outer one is kept, so
nothing is counted twice. `**` walks the whole tree below it, so keep it
under a narrow starting directory. The walk below `**` does not look inside
a folder that already matched (so `**/node_modules` never enters a
`node_modules` folder) and does not follow directory links or junctions.

### `detect`

Conditions that must **all** hold for the rule to be shown, e.g. only show
the npm rule when npm is installed. Each key takes a string or a list of
strings; with a list, every entry must hold.

| Key | Holds when |
| --- | --- |
| `path` | At least one path matches the pattern (same syntax as `paths`). |
| `command` | The program is found on `PATH`, trying the extensions in `PATHEXT` (so `npm` finds `npm.cmd`). Bare names only. |
| `registry` | The registry key exists. Starts with `HKLM`, `HKCU`, `HKCR` or `HKU` (or the long `HKEY_...` form). |

```toml
detect = { command = "docker", registry = 'HKLM\SOFTWARE\Docker Inc.' }
```

A rule whose conditions fail is not shown. A rule whose conditions hold but
whose paths do not exist is still returned with no paths; the UI decides
whether to show it.

### `estimate`

A rule's size is the space its paths take. That is also what its action
frees for most rules, but not for all of them, so the results page keeps
the two apart and only adds up the space that can be freed.

| Value | Space freed | Used by |
| --- | --- | --- |
| `size` (default) | The size of the paths that are not blocked. | Caches, temporary files, anything deleted or moved as a whole. |
| `after-action` | Unknown until the action has run; never counted. The card shows the size taken and says the rest is only known afterwards. | Virtual disks (`compact-vdisk`): compacting only gives back their free space. |
| `component-store` | DISM's component store analysis (`Dism /Online /Cleanup-Image /AnalyzeComponentStore`): backups and cache, when DISM reports reclaimable packages or recommends a cleanup. Needs administrator rights; without them, or when the analysis fails, nothing is counted and the card says why. | WinSxS, which is mostly hard links shared with the system. |

Values other than `size` need an action.

### `delete`

How a rule with action `delete` deletes its paths:

| Value | What happens | Use for |
| --- | --- | --- |
| `recycle` (default) | Moved to the Recycle Bin. The space is only freed once the Recycle Bin is emptied; until then the deletion can be undone from the History page. | Anything that is not regenerated by itself, above all the user's own files (`personal` rules). |
| `permanent` | Deleted for good, so the space is freed at once. Recorded in the journal as not undoable, so no undo button is shown. | Caches and temporary files that programs recreate automatically when needed. |

```toml
action = { type = "delete" }
delete = "permanent"
```

- Leaving `delete` out means `recycle`: when in doubt, stay recoverable.
- Only for action type `delete`; any other action with `delete` is an error.
- With `permanent`, files that another program has open are skipped and
  counted; they are **not** sent to the Recycle Bin instead.
- The rule's explanation must say which way it deletes, e.g. "deleted
  directly, not moved to the Recycle Bin".
- The finish page shows the two separately: space freed (deleted directly,
  and freed by commands, migrations and compaction) and space moved to the
  Recycle Bin.

### `admin`

`admin = true` marks a rule whose action needs administrator rights, for
all of its paths or only some of them (files under `C:\Windows`,
`C:\ProgramData`, `powercfg`, DISM, compacting a virtual disk).

```toml
action = { type = "delete" }
admin = true
delete = "permanent"
```

- When diskmate does not run as administrator, such a rule's action runs
  through the elevated helper `diskmate-helper.exe`: the first time,
  Windows shows the UAC prompt; the helper then serves later actions until
  it has been idle for five minutes. If the user declines, nothing runs and
  diskmate offers to restart itself as administrator instead.
- The helper only runs rules marked like this, only their own action, and
  only on paths the rule matches on that machine; forbidden paths are
  refused. Marking a rule `admin` therefore widens what runs with
  administrator rights: keep it to rules that really need it. The test
  `only_system_rules_run_as_administrator` lists them.
- Only for action types `delete`, `command` and `compact-vdisk`; any other
  action with `admin` is an error. Migrations never need it.
- The explanation should say that administrator rights are needed.

### File filters

`min_size` and `older_than_days` turn a rule from "these folders" into
"these files": instead of the matched paths themselves, the rule lists the
single files at or below them that pass **every** filter that is set. Only
those files count towards the rule's size and reclaimable space.

```toml
paths = ["%USERPROFILE%/Downloads"]
min_size = "100MB"       # at least 100 MB ...
older_than_days = 30     # ... and not modified for 30 days or more
```

| Field | Value | A file passes when |
| --- | --- | --- |
| `min_size` | A whole number with `B`, `KB`, `MB`, `GB` or `TB` (case-insensitive, 1 KB = 1024 bytes), or no unit for bytes. Greater than 0. | Its size (the logical file length) is **at least** this. |
| `older_than_days` | A whole number greater than 0. | Its last-modified time is **at least** this many days ago. A file with an unknown or future time never passes. |

- A matched file is checked itself; a matched folder is searched all the
  way down. The search does not follow directory links or junctions and
  skips folders it cannot read.
- The search walks everything below the matched folders, so point `paths`
  at specific folders, not at `%USERPROFILE%` or a whole drive.
- Filters only work with action `delete` or `none`, which act on single
  files, and not on `forbidden` rules: protection never depends on file
  size or age. A file inside a forbidden path is still listed as blocked.

## Forbidden paths

A `forbidden` rule marks paths that must never be touched, such as
`%WINDIR%/System32`. Forbidden rules take priority over all other rules:

- A path matched by any rule is **blocked** when it is a forbidden path,
  lies inside one, or contains one (acting on it would reach the forbidden
  path). Comparison ignores case and the kind of separator.
- Blocked paths still show their size, but never count as reclaimable and
  no action may run on them.
- Forbidden paths are protected even when the forbidden rule's own `detect`
  conditions fail.

Code that runs actions must check `Resolved::forbidden_by(path)` right
before touching a path.

## Reclaimable space

After a scan, the engine looks up the size of every matched path (both the
logical size and the space allocated on disk) and adds them up per rule:

- `total`: all matched paths that were scanned.
- `reclaimable`: the same, minus blocked paths. Zero for rules whose action
  is `none` and for forbidden rules.

Paths shared by two different rules are counted in both rules.

## Errors

Loading a rules directory never stops at a bad file. Each problem is
reported with the file name and skipped; the remaining rules still load:

- Invalid TOML, a missing or unknown field, or a wrong type: the message
  gives the line and column.
- A value that is not allowed (bad `id`, relative path, unknown action
  type, ...): the message names the rule and the field.
- Two files using the same `id`: the second is skipped, and the message
  names both files.

## Bundled rules

The rules shipped with diskmate are in `rules/`, one folder per group
(`system`, `browser`, `chat`, `personal`, `dev`) plus `forbidden/` for the
protected paths. A test loads them all and fails on any error:

```powershell
cargo test -p diskmate-rules --test bundled_rules
```

To see what each rule matches on your machine (and check that no rule
reaches a forbidden path), run the ignored test by hand:

```powershell
cargo test -p diskmate-rules --test bundled_rules -- --ignored --nocapture
```

When adding a rule, run it on a real machine first and make the explanation
say what the item is, what happens if it is removed, and whether it can be
recovered.
