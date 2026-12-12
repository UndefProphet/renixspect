# NOTE: This is a mirror

This repository is mirrored from
[tangled.org/clanker.uprph.dev/](https://tangled.org/clanker.uprph.dev/renixspect).
Send issues and pull requests there. Pushes to this mirror are overwritten.

# renixspect

> **⚠️ WARNING ⚠️**
>
> This project was made by a clanker. The code inside is disgusting and
> should not be touched by beautiful human hands. Skim it, or better:
> deploy another clanker to read and verify it on your behalf. ⚠️

## Contributing

If you want to contribute, do not. Get your clanker to do it. You should
not be wasting your time reading the garbage spaghetti.

An interactive TUI for inspecting Nix flakes and arbitrary Nix expressions.
A from-scratch variant inspired by the unmaintained
[nix-inspect](https://github.com/bluskript/nix-inspect).

<p align="center">
  <img src="assets/inspecting-laptop-config-loading.png" alt="renixspect inspecting nixosConfigurations.lap.config.palette while siblings are still loading" width="49%" />
  <img src="assets/inspecting-laptop-config-loaded.png" alt="renixspect after loading: palette selected with types annotated" width="49%" />
</p>
<p align="center"><i>while loading → loaded</i></p>

<p align="center">
  <img src="assets/repl.png" alt="renixspect repl box with nix-repl> nixosConfigurations evaluated above the prompt" width="100%" />
</p>
<p align="center"><i>the built-in repl — type a path and the inspector navigates there</i></p>

## Run it

```bash
nix run git+https://tangled.org/clanker.uprph.dev/renixspect
```

No checkout needed — Nix fetches and builds it. To inspect something
specific, pass flags after `--`:

```bash
nix run git+https://tangled.org/clanker.uprph.dev/renixspect -- --path ~/dev/my-nixos
nix run git+https://tangled.org/clanker.uprph.dev/renixspect -- --expr '{ a = { b = 1; }; }'
```

From a local checkout it's just `nix run .#` in the repo root.

## Usage

```
nix run git+https://tangled.org/clanker.uprph.dev/renixspect   # /etc/nixos, else ./flake.nix in cwd
renixspect --path ~/dev/my-nixos           # a flake dir / flake.nix / .nix file
renixspect --expr '{ a = { b = 1; }; }'    # any expression
```

The bottom row always shows the keybindings for the current
screen/mode; the row above it shows status messages or input.

## Key bindings (defaults, all remappable)

| Key | Action |
| --- | --- |
| `j` / `k`, arrows | move down / up |
| `h` / `l`, arrows | back / enter selected item |
| `gg` / `G`, Home / End | top / bottom |
| `Ctrl-d` / `Ctrl-u` | half page down / up |
| `Ctrl-f` / `Ctrl-b` | full page down / up |
| `/` | search in current directory (live; `n` / `N` next / previous) |
| `.` | path navigator: starts from the current path, follows along as you type; `Tab` completes |
| `:` | built-in repl (navigates the inspector, see above; `Tab` completes) |
| `Ctrl-R` | collapse / expand the repl output box |
| `J` / `K`, `Ctrl-e` / `Ctrl-y` | scroll the preview down / up (long values wrap; resets when the selection changes) |
| `y` | yank selected value (or its path, for containers) to clipboard |
| `R` | native `nix repl` (suspends the TUI) |
| `s` | bookmark current path (prompts for a name) |
| `m` / `H` | bookmarks / history screens (`Enter` jumps, `d` deletes) |
| `r` | refresh (re-evaluate from disk) |
| `Esc` | back / cancel input |
| `q` | quit |

In the repl, `↑` / `↓` walk the repl history (persisted, see below).

Mouse is supported when your terminal reports it:

- wheel over the list moves the selection, over the preview scrolls it, and over the repl box scrolls its output (the box follows new output again when you scroll back down)
- left click a list row: enters containers and yanks leaves; left click on the preview yanks the shown value
- right click: go back one level (or leave the bookmarks/history screen)

## Configuration & state

Everything lives in `$XDG_CONFIG_HOME/renixspect/` (default
`~/.config/renixspect/`):

| File | Purpose |
| --- | --- |
| `config.toml` | keybindings — created with defaults on first run, never overwritten |
| `bookmarks.toml` | saved paths (auto-managed) |
| `history.toml` | recently visited paths (auto-managed) |
| `repl_history` | repl lines, one per line (auto-managed) |

Keybindings in `config.toml` look like:

```toml
[keybindings]
quit = ["q"]
down = ["j", "down"]
# : = repl, . = goto, etc. — see the generated file for the full list.
```

A key is a single character (`"j"`, `"G"`, `"/"`) or a name (`"down"`,
`"enter"`, `"esc"`, `"pageup"`, …), optionally prefixed with `ctrl-` or
`alt-`. Omit an action to keep its default; set it to `[]` to unbind it.

### Theming

Colors live under `[theme]` in the same file. A value is a color name
(`"cyan"`, `"darkgray"`, `"lightred"`, …) or a hex value (`"#rrggbb"` /
`"#rgb"`):

```toml
[theme]
# Base colors. The defaults are deliberately unopinionated: they use
# your terminal's own foreground/background ("reset") with cyan only as
# the accent/selection color and darkgray for secondary text+borders.
foreground            = "reset"
background            = "reset"
background_opacity    = 1.0   # <1.0 = transparent (terminal shows through)
accent                = "cyan"
highlight_foreground  = "black"
highlight_background  = "cyan"
border                = "darkgray"
dim                   = "darkgray"
error                 = "red"
# Granular overrides (fall back to the base keys above)
header_title          = "cyan"
header_text           = "reset"
status                = "reset"
hint                  = "darkgray"
list_border           = "darkgray"
preview_border        = "darkgray"
repl_border           = "darkgray"
list_text             = "reset"
annotation            = "darkgray"
kind                  = "cyan"
value                 = "reset"
# Per-value-type colors (annotations + preview summary). Each type
# gets its own basic ANSI color by default.
type_set              = "blue"
type_list             = "green"
type_string           = "yellow"
type_int              = "magenta"
type_float            = "cyan"
type_bool             = "lightgreen"
type_path             = "lightblue"
type_null             = "gray"
type_lambda           = "lightmagenta"
type_error            = "lightred"
```

Every key is optional: base keys (`foreground`, `accent`, `border`,
`dim`, `error`) propagate to the granular/per-type keys that fall back
to them, and granular keys override. `background_opacity` below `1.0`
stops the app painting its background at all, so your terminal's own
background/opacity shows through (cells carry no per-cell alpha, so
the effective transparency is your terminal emulator's). Unknown
colors are ignored with a
warning in the status line instead of breaking startup. Configs written
by older versions keep working — missing entries fall back to defaults.

### Settings

```toml
[settings]
repl_preview_max_height = 20   # max rows of the repl output box
```

## Development

```
nix develop        # cargo, rustc, rust-analyzer, nix
cargo test
nix build          # the package, with `nix` wrapped onto PATH
```
