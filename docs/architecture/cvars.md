A console variable (cvar) is a named, typed engine setting with help text and a valid range. The `cvars` crate owns the registry, the cfg parser and the layers. Crates declare their cvars; `apps/viewer/src/settings/` builds one `Registry` at startup from those declarations and the cfg files in `apps/viewer/config/`, which are embedded in the binary.

## Names

Names are lowercase dotted paths of `a-z`, `0-9` and `_`, at most 64 bytes, and every segment starts with a letter. The first segment says who owns the value.

| Prefix | Owner | Example |
| --- | --- | --- |
| `r.` | Renderer settings, `render::RenderSettings`; `r.vsync` belongs to the viewer | `r.shadow.csm.distance` |
| `env.` | The scene environment, `render::Environment`; scenes set it | `env.sun.elevation` |
| `sg.` | Scalability groups and the graphics preset | `sg.shadow` |
| `camera.`, `t.`, `ui.` | The viewer | `t.max_fps` |

Cvars that share a settings struct follow its field path: `r.shadow.csm.distance` is `RenderSettings::shadow.csm.distance`.

## Declarations

A crate declares each cvar with a typed constructor: `CVar::bool`, `int`, `float`, `vec2`, `vec3`, `vec4`, `color` or `enumeration`. It takes the name, help text (at most 256 bytes), a range for `int`, `float` and the vectors, and the settings field. A color is 0 to 1 per channel. A declaration has no default. `.scene()` marks a cvar that scenes set. A `Section` groups a crate's declarations and maps its settings struct into the viewer's `Settings`.

## Defaults

Defaults are data, in three kinds of file:

- `defaults.cfg` has one `name value` line for every cvar that no scalability group sets. That includes `sg.preset` and each group's default level, such as `sg.shadow medium`, and the scene cvars.
- `scalability.cfg` has a `[sg.<group> <level>]` section for each level of each group: `low`, `medium`, `high` and `ultra`. Every level of a group sets the same cvars, and a grouped cvar appears in no other group and not in `defaults.cfg`.
- `presets/<level>.cfg` lists the level each group takes under that `sg.preset` value, such as `sg.shadow high`.

Medium is the baseline: it holds the reference values, and the other levels scale from it. A new cvar that replaces a constant takes the constant's value at medium, so adding it changes nothing.

Building the registry checks all of this. A missing, duplicate, unknown, out-of-range or inconsistent value fails startup with an error that names the file and, where one applies, the line, and the viewer's registry test fails the same way. Scalability and preset files can't set scene cvars or the `sg.` cvars.

## Layers

Each cvar resolves to the highest layer that sets it.

| Layer | Set by |
| --- | --- |
| Session | `+name value` arguments, MCP `set_cvars` and benchmarks; `reset_cvars` clears it |
| User | The settings panel, saved in `settings.cfg`; `reset_cvars` with `user: true` clears it |
| Scene | The open scene, for scene cvars only |
| Scalability | The current level of the cvar's group |
| Default | `defaults.cfg` |

A group's level comes from its own Session or User value, else from the `sg.preset` file, else from its default. Writing a User value clears that cvar's Session value. Opening a scene replaces the Scene layer and clears the User and Session values of scene cvars. `get_cvars` reports which layer each value comes from.

## User file

The viewer saves the User layer to `settings.cfg` in the platform config folder, separate from the cache:

| Platform | Folder |
| --- | --- |
| Windows | `%APPDATA%\Radia` |
| Linux | `$XDG_CONFIG_HOME/radia`, else `~/.config/radia` |
| macOS | `~/Library/Application Support/Radia` |

Only absolute environment paths count. With no usable folder the viewer logs once and runs without saving.

The file uses the cfg format of the embedded files: one `name value` line per cvar, with `#` comments, in declaration order. Scene cvars are never written. It is untrusted input, loaded once at startup before the first scene view. A file over 64 KiB is rejected whole. After 1,024 entries loading stops. A malformed line, a section header, an unknown name, a scene cvar or an invalid value is logged with its line number and skipped, and the rest still apply.

Whenever a saved User value changes, the viewer serializes the layer and hands the text to a saver thread. The hand-off holds one pending text, and the newest replaces it. The saver writes `settings.cfg.tmp` and renames it over `settings.cfg`. `Viewer::close` flushes the pending text within the close limit.

Any command-line argument that starts with `+` sets a cvar: the name is the rest of the argument and the value is the next argument, as in `+r.vsync false` or `+env.sun.color "1 0.9 0.8"`. Entries are repeatable and write the Session layer after the user file and the initial view. A bad entry fails startup with the entry named, including a name with no value, a value that starts with `+`, and a bare `+`. A value that starts with `-` is still a value, so `+env.sun.azimuth -30` works. Values parse like cfg values. The viewer applies the entries again after every scene switch, so they hold for the whole run.

`--headless` neither loads nor saves `settings.cfg`, so live checks stay reproducible and `reset_cvars` with `user: true` can't wipe the owner's settings. The `+name value` arguments work headless.

## Adding a cvar

1. Add the field to the settings struct, named after the cvar's path.
2. Declare the cvar next to its siblings.
3. Give it a value in `defaults.cfg`, or at every level of its group in `scalability.cfg`, with medium equal to the current behavior. A cvar that a group sets gets a range that reaches past its lowest and highest group values, from about half the lowest to 1.5 to 2 times the highest, and stops short only at a hard limit such as an array size.
4. Leave it out of the settings panel unless a person needs to change it there; MCP `set_cvars` reaches every cvar.
