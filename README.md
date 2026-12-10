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

![renixspect inspecting nixosConfigurations.lap.config.services](assets/inspecting-laptop-config.png)

## Usage

```
nix run github:<you>/renixspect            # /etc/nixos, else ./flake.nix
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
| `y` | yank selected value (or its path, for containers) to clipboard |
| `R` | native `nix repl` (suspends the TUI) |
| `s` | bookmark current path (prompts for a name) |
| `m` / `H` | bookmarks / history screens (`Enter` jumps, `d` deletes) |
| `r` | refresh (re-evaluate from disk) |
| `Esc` | back / cancel input |
| `q` | quit |

In the repl, `↑` / `↓` walk the repl history (persisted, see below).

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
# Base colors
foreground            = "#ebdbb2"
background            = "#282828"
background_opacity    = 1.0   # <1.0 = transparent (terminal shows through)   # optional; defaults to the terminal's
accent                = "#fabd2f"
highlight_foreground  = "#282828"
highlight_background  = "#fabd2f"
border                = "#504945"
dim                   = "#928374"
error                 = "#fb4934"
# Granular overrides (fall back to the base keys above)
header_title          = "#fabd2f"
header_text           = "#ebdbb2"
status                = "#ebdbb2"
hint                  = "#928374"
list_border           = "#504945"
preview_border        = "#504945"
repl_border           = "#504945"
list_text             = "#ebdbb2"
annotation            = "#928374"
kind                  = "#fabd2f"
value                 = "#ebdbb2"
# Per-value-type colors (annotations + preview summary)
type_set              = "#83a598"
type_list             = "#fe8019"
type_string           = "#b8bb26"
type_int              = "#d3869b"
type_float            = "#d3869b"
type_bool             = "#d65d0e"
type_path             = "#8ec07c"
type_null             = "#928374"
type_lambda           = "#b16286"
type_error            = "#fb4934"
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
