`apps/viewer` is a desktop game editor and creation IDE built in `egui`. The engine will also host the social game's own interface later. These guidelines govern how its desktop interface is structured, styled, and operated around a 3D viewport-first workflow.

Exact colors, spacing numbers, and font sizes live in `apps/viewer/src/ui/theme.rs`. Treat `theme.rs` as the single source of truth for visual tokens so this document does not drift from code.

## Workspace and chrome

- **Viewport first**: the 3D viewport is the primary workspace. Keep title bars, toolbars, and panels quiet, compact, and low-contrast relative to the scene. Leave the viewport unobstructed by default.
- **Disappearing chrome**: chrome serves the current task and never advertises features. Sidebars, inspectors, and diagnostic panels collapse cleanly and reopen via fast shortcuts or a command palette.
- **Structure felt, not seen**: soften borders and separators so hierarchy comes from surface contrast, spacing, and alignment rather than loud grid lines.
- **Layer stack**: separate the interface into clear layers from bottom to top: 3D viewport, docked panels and toolbars, then anchored popovers, dropdowns, context menus, and tooltips. Keep floating overlays temporary; persistent tools belong in a docked panel or dedicated view.
- **Cohesive 3D editor conventions**: connect viewport, hierarchy, inspector, and diagnostic tools (such as the profiler) into one workflow. Follow standard 3D editor patterns where they cut learning cost, and place contextual help and inline diagnostics where the user is already looking instead of forcing them to a distant tab.
- **Window and resize fluidity**: support smooth resizing, split-pane adjustments, and full-screen mode without reflow jitter. Distinguish active and inactive window states clearly, and keep dialogs, popovers, and menus bounded inside the window so they never clip off-screen.
- **Responsive bounds and scaling**: verify layouts in narrow panes, short windows (such as 13-inch displays), and High-DPI scaling. Truncate overflowing names and paths cleanly with an ellipsis and expose the full value in a tooltip.
- **Cross-platform conventions**: respect OS display scaling, platform modifier keys (`Cmd` on macOS, `Ctrl` on Windows and Linux), and native clipboard and input behavior.

## Layout, alignment, and grouping

- **4px spacing rhythm**: follow the 4px-based spacing scale in `theme.rs`. Keep gaps inside a group noticeably tighter than gaps between groups.
- **Labeled input alignment**: place labeled inputs (fields, dropdowns, sliders, spinners) on separate lines with their controls left-aligned vertically. Skip left-alignment when one label is more than double another's length. Align only immediate neighbors or controls separated by a single element.
- **Compact vs. narrow layouts**: use at most two columns only when inputs are short and labels are concise (roughly 10 characters or fewer). When an input is wide or horizontal space is tight, place the label above the control instead of beside it.
- **Buttons and links**: align independent buttons to the left beneath related controls. Keep 2 to 3 short buttons on one line; never arrange buttons in multi-column grids.
- **Lists, trees, and tables**: size columns so common values fit without horizontal scrolling. Never place unrelated controls to the right of a list, tree, or table, because users read them as dependent on the list.
- **Choose grouping by scale**:
  - Use **group headers** when each group has fewer than 10 controls, there are 3 or more controls total, and the panel stays within roughly twice its default height.
  - Use **tabs** when a group exceeds 10 controls or vertical bounds, keeping tab counts to 8 or fewer.
  - Use **master-detail** when there are more than 8 groups or the set of groups is dynamic.
- **Density scaling**: build components against `theme.rs` spacing and height tokens so compact and default density modes propagate cleanly without clipping text or breaking alignment.

## Color, surfaces, and typography

- **Surface elevation ladder**: avoid harsh pure black (`#000000`) for dark canvases. Use a deep near-black base with stepped neutral surface layers and subtle low-opacity hairlines instead of heavy borders or drop shadows.
- **Restrained color**: reserve one primary accent strictly for focus rings, active selection, and primary actions. Use semantic colors (red, amber, green) only for status, warnings, and errors, never for decoration. Keep equal-lightness colors perceptually balanced (LCH/OKLCH) so contrast stays readable.
- **Typographic hierarchy**: establish hierarchy with font weight, size, and contrast before adding boxes or divider lines. Use a clean sans-serif for UI labels, and monospace with tabular or right-aligned figures for live numeric readouts (profiler timings, coordinates, memory sizes).
- **Iconography**: use crisp, uniform icons from `apps/viewer/src/ui/icons.rs` with consistent stroke weight and sizing. Pair every icon-only button with a tooltip naming the action and its shortcut.

## Interactions and responsiveness

- **Speed as UX**: UI interactions, drags, and panel toggles must respond on the next frame with zero noticeable lag. Update the viewport live while dragging sliders or toggling settings rather than hiding changes behind an "Apply" button.
- **Scale to large data**: virtualize long lists, trees, logs, and timelines so only visible rows are laid out and drawn. Heavy scenes, large logs, and deep profiler histories must not cause scroll or resize hitches inside the 60 fps frame budget.
- **Complete control states**: give every interactive control clear rest, hover, active, selected, focused, and disabled states.
- **Purposeful motion**: keep transitions fast and subtle, using motion only to communicate state changes or preserve spatial orientation.
- **Progressive disclosure**: show the controls needed for the current task and collapse secondary or diagnostic options by default. Reject wall-of-knobs panels.
- **Restraint and sensible defaults**: ship opinionated defaults that work out of the box. Do not add a setting or toggle when a better default solves the problem, and remove dead controls when features change.
- **Viewport input safety**: never steal camera or viewport input when a widget is not hovered or focused. When a text field or menu has focus, contain keyboard input to it and release focus cleanly on `Escape` or an outside click.
- **Keyboard ergonomics**: support `Escape` to dismiss popovers, menus, and transient overlays. Keep shortcuts predictable and avoid single-key shortcuts that conflict with WASD fly navigation.
- **Edge cases and unhappy paths**: handle empty collections, missing or corrupted data, rapid repeated clicks, and very long labels deliberately without breaking layout or leaving stale state behind.

## Accessibility

- **Contrast**: meet at least 4.5:1 contrast for body text and 3:1 for large text, icons, and interactive control boundaries.
- **Never color alone**: pair status colors with an icon, text label, or distinct shape so warnings, errors, and selection states stay readable without relying on hue.
- **Keyboard focus**: draw a visible focus ring on every focusable control and keep tab order logical from top-left to bottom-right.
- **Hit targets**: keep interactive targets and resize handles forgiving to click; never make clickable controls 1px-thin traps.
- **Motion safety**: avoid flashing, strobing, or gratuitous animation.

## Patterns

- **Choosing the right control**:
  - Use a **segmented control** or **radio group** for 2 to 4 mutually exclusive options where all choices should stay visible. Use a **dropdown** for more than 4 options or dynamic lists.
  - Use a **slider** when bounds are finite and visual proportion matters (opacity, exposure range). Use a **numeric scrubber** when values are unbounded or precision matters (position, rotation, scale). Always allow clicking a slider or scrubber to type an exact value.
  - Use at most **one primary button** per panel or dialog. Style destructive actions distinctly and separate them visually from safe actions.
- **Inspectors and numeric fields**: support click-and-drag value scrubbing on numeric inputs, show an explicit mixed-value state when multiple items with different values are selected, and provide a quick reset-to-default action.
- **Units and numeric stability**: always display units (`m`, `ms`, `MiB`, `deg`, `EV`) and keep decimal precision fixed on live readouts so numbers do not jitter horizontally as values change.
- **Viewport overlays**: anchor HUDs and viewport toolbars to corners with a subtle translucent backing so text stays legible over both bright skies and dark shadows. Pass pointer events through non-interactive overlay regions.
- **Menus and toolbars**: group related menu commands with separators, right-align keyboard shortcuts, and disable unavailable commands rather than hiding them so users learn where commands live. Keep toolbars scannable; use icon-only buttons for universal actions and icon-plus-label when clarity needs it.
- **Tooltips**: appear after a brief hover delay, never contain interactive controls, and include the action's keyboard shortcut in muted text when one exists.
- **Drag and drop**: show a clear drag preview, highlight valid drop targets distinctly from invalid ones, and cancel the drag cleanly on `Escape` without mutating state.
- **Popovers vs. panels vs. dialogs**: use an anchored popover for quick, transient adjustments tied to one control; use a docked panel for tools kept open during work; use a modal dialog only when an action is destructive or cannot proceed without an explicit choice.
- **Search and filtering**: provide instant incremental filtering on trees, lists, and logs, with a clear "no matches" state and a one-click clear button.
- **Selection and reversibility**: prefer undo/redo over confirmation dialogs for normal edits. Reserve confirmations for irreversible actions.
- **Workspace memory**: persist user layout choices (panel visibility, split ratios, active tabs) across sessions where sensible, and offer a way to reset the layout to defaults.
- **Contextual help**: keep panels free of inline explanatory paragraphs. Put concise explanations and shortcuts in tooltips or a contextual help trigger.
- **Data visualization and diagnostic views**: in timelines, graphs, and profiler views, keep category colors consistent across subviews, show exact values on hover, align numeric columns with tabular figures, and make pan/zoom interactions smooth and predictable.

## Anti-patterns to reject

- Nested scroll areas that trap wheel input or fight each other.
- Layouts that shift or jitter when live numbers change digit count.
- Disabled controls with no hint of why they are unavailable.
- Icon-only buttons without tooltips, or ambiguous icons that require guessing.
- Modal popups used for routine status updates or non-destructive confirmations.
- Hardcoded colors, font sizes, or pixel margins inside a view instead of `theme.rs` tokens.

## Feedback and long operations

- **Inline validation**: show input errors directly beside the invalid field as the user edits, not only in a log panel.
- **Non-blocking status**: use subtle status bar updates or transient toasts for background events (shader hot-reload, capture saved) instead of modal popups.
- **Progress and cancellation**: show determinate progress when work is measurable, a subtle busy indicator when it is not, and a visible cancel action for anything slow.
- **Honest states**: design empty, loading, and error states deliberately. State what is missing or what failed, and offer a direct next action when one exists.

## Consistency and shared components

- Build views from `apps/viewer/src/ui/components/` and tokens from `apps/viewer/src/ui/theme.rs`.
- Promote any UI pattern used in two places to a shared component instead of styling it inline twice.
- Keep control heights, corner radii, padding, and icon sizes uniform across toolbars, panels, and menus.

## Writing

- Use sentence case for headings, panel titles, menus, labels, and buttons ("Render settings", not "Render Settings").
- Label actions with a specific verb ("Reset camera", "Save capture", "Clear logs") rather than generic labels ("OK", "Submit", "Go").
- Keep labels concise. Drop filler words and trailing punctuation on buttons and short labels.
- Write error messages in plain English: state what failed and what the user can do next. Never expose raw internal error paths or debug formatting in user-facing labels.
