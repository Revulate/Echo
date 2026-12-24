# Architecture

Echo is a Rust desktop chat client for Twitch built on Zed's GPUI framework
(through a small, reproducible fork; see [GPUI_FORK.md](GPUI_FORK.md)). This
page is the orientation map for contributors: where things live, how data
moves, and the invariants the renderer depends on.

## Data flow

Data flows **backend (Tokio, off the UI thread) -> bridge -> GPUI state
entities -> canvas renderer**.

```mermaid
flowchart TD
    IRC[IRC / history / provider updates] --> Events[Per-channel observer queue]
    Events --> Drain[ChatBackend UI drain and event coalescing]
    Drain --> Model[Shared channel ChatState snapshot]
    Model --> A[Split A: retained ChatView and CanvasMessageList]
    Model --> B[Split B: independent viewport, scroll, selection]
    A --> Layout[Local and shared layout caches / height index]
    B --> Layout
    Layout <--> Workers[Bounded shared layout worker queue]
    Layout --> Visible[Visible rows and prepared paint commands]
    Visible --> Canvas[Custom viewport element]
    Visible --> Fallback[GPUI element fallback for unsupported segments]
    Media[Shared static / animation / URI media caches] --> Visible
    Canvas --> Scene[GPUI scene and texture batches]
    Fallback --> Scene
    Scene --> Windows[Windows: Direct3D 11]
    Scene --> Linux[Linux: wgpu on Wayland / X11]
    Wakes[Per-canvas wakers] --> A
    Wakes --> B
```

## Source map

- `src/backend/`: everything that talks to Twitch and the emote providers,
  off the UI thread.
  - `irc/`: the Twitch IRC connection, built on `twitch-irc`.
    `connection.rs` is the read-connection supervisor (watchdog, reconnect
    backoff) and `connection/` holds one file per concern: PRIVMSG ingestion,
    USERNOTICE, whispers, moderation lines, sending, confirming `/me`,
    anonymous mode, history loading, emote loading, retokenizing, self state,
    system rows, chatters, activity and blocked-user visibility.
    `message_rules.rs` there evaluates filters and highlight rules for live
    chat, history and `/fakemsg` alike. `moderation_rows.rs` there keeps one
    row per moderation action: IRC and EventSub both report bans, timeouts,
    clears and deletions, in either order, and only EventSub names the
    moderator. `format.rs` holds the
    text helpers shared by ingestion, history and chat replay;
    `join_scheduler.rs` paces JOINs process-wide; `room_state.rs` and
    `user_colors.rs` keep per-channel and per-user state.
  - `twitch_api.rs` (Helix) with typed failures in `api_error.rs`;
    `eventsub.rs` (the EventSub WebSocket client) with payload decoding and
    the surfacing policy in `eventsub/notification.rs`. `eventsub/moderate.rs`
    decodes `channel.moderate`, which needs scopes older logins lack; without
    them the narrower topics it covers are requested instead.
    `eventsub/held_message.rs` asks for the decision about the user's own
    message, only in a channel where AutoMod held one.
    `live_alerts.rs` polls Helix for the channels on the go-live alert list,
    open or not, only while that list has entries.
    `notifications.rs` shows desktop notifications from its own thread. On
    Windows a release build outside a benchmark profile registers Echo's name
    and icon for them with the first toast, under
    `HKCU\Software\Classes\AppUserModelId\com.echo.chat`; turning Desktop
    notifications off removes the key and the icon file again.
    `sounds.rs` saves events added after 1.2.1 under `added_events` in
    `sounds.json`, because older builds refuse a file whose `events` names one
    they do not know.
  - `emotes/`: the providers (`twitch.rs`, `bttv.rs`, `ffz.rs`, and 7TV REST
    in `seventv.rs`), the 7TV EventAPI (`seventv_eventapi.rs`), the BTTV
    socket for live channel emotes (`bttv_live.rs`), personal emotes
    (`personal.rs`), refresh scheduling (`refresh.rs`), the disk codec
    (`cache_codec.rs`), the per-channel lookup-map publication
    (`publication.rs`) and the lock-free lookups chat ingestion reads
    (`lookup.rs`).
  - History: `history.rs` (the recent-messages API) and the per-channel disk
    store in `history_cache.rs`. History rows get the filters and highlights
    of live chat, silently; mentions among them join Activity
    (`irc/connection/activity.rs`) unless the user cleared or removed them;
    what was dismissed is saved with Activity, not how far it reaches. Rows
    from the disk store take over the highlight just decided for the same
    message when the API returns it. Readable per-day text logs are in
    `history_cache/readable_logs.rs`, decoders for older cache formats in
    `history_cache/legacy.rs`.
  - Badges, cosmetics (name paints, personal emotes), commands, filters,
    highlights, moderation, notifications, sounds, uploads, updates, and
    settings (`settings.rs`, with secret storage in `settings/secrets.rs`).
  - Some one-line modules (for example `models.rs`, `deduplicator.rs`,
    `link_types.rs`, `cosmetics_core.rs`) only re-export an extracted crate
    (see Workspace members), so the `crate::backend::...` paths resolve.
  - `spellcheck.rs` judges the words of a draft with the system's spell checker
    (Windows only) on its own thread, which exists only while words are asked
    about. The UI reads verdicts from its bounded cache. The words worth asking
    about come from `echo_text_core::spelling`.
  - Functions that publish chat, history or whisper rows take a
    `&blocked_users::VisibilityCommit`, so they can only run while the
    visibility commit gate is held; `lock_utils.rs` documents the lock order.
- `src/backend/bridge/`: the UI's entry point for backend work (initialization
  and shutdown, chat, emotes, auth, moderation, events and metrics, and
  settings wrappers). Backend operations that run on the backend runtime go
  through it. UI code also imports backend types and calls cheap read-only
  lookups (cached room state, emote and user lookups, metrics counters)
  directly. Settings are the documented exception for writes: the settings UI,
  and components that persist a preference, read and write
  `crate::backend::settings` directly rather than through the bridge's
  settings wrappers.
- `src/backend/slots/`: message tokenization into render units and emote
  resolution. Resolver versions are bumped deliberately; don't cascade emote
  version bumps automatically. Only a message with Bits looks for cheermotes:
  `backend/cheermotes.rs` fetches a channel's set on its first cheer and then
  reparses the rows that waited; `echo_core::cheermote` matches the words.
- `src/state/`: GPUI `Entity` state: `AppState`, per-channel
  `ChatBackend`/`ChatState`, the bounded `MessageBuffer` with its
  version-keyed cached snapshot, retention, and layout eviction. Cross-thread
  change detection uses **version polling** (atomic counters in
  `echo_core::version_registry`), not push notifications. `state::install_domain_ports`
  binds the extracted crates' ports at startup.
- `src/components/chat/canvas_renderer/`: the hot path. Each chat view is one
  custom canvas, not an element per token. `text_shaping.rs` (with
  `text_shaping/` for badges, emotes, embeds, day dividers, the layout
  builder and tracing) produces shaped layouts, cached per split and in the
  shared `global_layout_cache.rs`; `async_layout.rs` runs layout off the UI
  thread; `painter.rs` and `painter/` paint visible rows only (including the
  wakers in `painter/wake.rs` and async-layout completion in
  `painter/async_layouts.rs`); `seventv_paint.rs` composites 7TV name paints
  using the fork's glyph-mask API; `bounded_map.rs` holds bounded memo tables
  for cheap-to-recompute values. The layout model, hit testing, multi-message
  selection, line buffering, font metrics, text-run interning, paint-layer
  order and the 7TV paint recipe live in `crates/echo-chat-render`, and the
  Fenwick height tree (O(log n) scroll lookups), bidi analysis and the
  eviction cache in `crates/echo-render-core`; renderer code imports those
  crates directly. The root `layout.rs` keeps only the theme- and
  settings-dependent part.
- `src/components/`: the rest of the UI, by feature area.
  - `chat/`: chat panes, headers, the composer and the channel popout.
    `chat_input_renderer.rs` draws composers and holds their drafts;
    `composer_host.rs` is what a composer does through its window (sending,
    pasted batches, uploads, completions, reply targets), which is the main
    window or a channel popup. `chat_input_renderer/spelling.rs` decides which
    draft words are underlined as misspelled.
  - `overlays/`: in-window overlays and the popouts that host them. The emote
    picker is `overlays/emote_picker/`: one grid core (`core.rs`, `grid.rs`,
    `rows.rs`, `signals.rs`, prefetch and stability tracking) shared by the
    inline (`inline.rs`) and popout (`popout.rs`) hosts. The user card is
    `overlays/user_card/` (`view.rs`, `note.rs`, `recent_messages.rs`,
    `mod_actions.rs`, `badges.rs`), opened in its own window by
    `user_card_popout.rs`. `overlays/image_ready.rs` is the "an image became
    ready" repaint signal: one generation counter, with a last-seen
    generation per consumer, so every consumer sees every signal.
  - `settings/`: the settings surface, its navigation tree, pages
    (`sections/`) and widget primitives (see Settings UI conventions).
  - `tabs/`: the tab bar (`tab_bar_renderer.rs`, with tab items, menus and the
    side column in `tab_bar_renderer/`) and its benchmark-fixture adapter
    (`benchmark_hooks.rs`).
  - `streamer_overlay/`: the borderless streamer overlay window (see Native
    windows).
  - `ui/`: shared building blocks written directly on GPUI: the window root,
    button behaviour, the visual primitives in `ui/primitives/` (see UI
    primitives), menus, the single-line text input (`ui/input/`, including the
    mixed-direction geometry probe in `bidi_probe.rs` used by the feedback
    benchmark), accessibility helpers, the native-window root and
    `singleton_window.rs` (see Native windows).
  - `common/`: helpers shared by several areas, such as moderation buttons
    and policy and the capped unread-count label (`count_label.rs`).
  - `auth/`, `sidebars/`, `splits/`, `top_bar/`, `debug_popup.rs` and
    `logo.rs`.
- `src/cache/`: the image and emote pipeline. `service.rs` starts it from
  backend initialization, before the first window; the disk layer's lookups
  wait up to 1 s for its persisted index to load, and its index writes wait
  for the load to finish. `loader.rs` (loading and off-thread decode), `uri_layer.rs`,
  `inspector_image.rs` (the image preview window's full-size load),
  `native_sizes.rs` and `animation_source.rs` are implemented here; the
  memory, disk and frame layers and the warming tracker come from
  `crates/echo-media-cache`, and the budgets, stats and preload plans from
  `crates/echo-cache-policy`, re-exported under the `crate::cache::*` paths.
- `src/managers/`: app-shell coordination that is not itself a view: the
  frame-rate controller, dynamic tick scheduler, the polling coordinator
  (its `PollLoop` and `Cadence`, with queued `UiAction` routing in
  `polling_coordinator/ui_action_dispatch.rs`), the composer input manager
  (one draft per split, and the sent messages every window shares), render hooks, and the tab, split-layout and overlay
  managers. Rendering is event driven with mode-aware frame caps (focused,
  idle, unfocused); don't add constant repaint loops.
- `src/app.rs` and `src/app/`: the top-level `EchoApp` view, with the split
  menu (`split_menu.rs`), the activity rail (`activity_rail.rs`), the
  pending-UI-work pass that drains backend queues needing `EchoApp`-owned
  entities (`pending_ui_work.rs`; filling one of those queues in
  `backend/ui_actions.rs` wakes the pass instead of waiting for its
  mode-dependent timer), the settings importer's app side and the
  benchmark drivers. `src/event_handlers.rs` wires hotkeys and actions; every
  hotkey is a `HotkeyAction`.
- `src/main.rs` installs the panic hook, the single-instance lock and the
  global allocator: the system heap on Windows (GPUI's application manifest
  opts into the segment heap) unless the `windows-mimalloc` feature is
  enabled, mimalloc on Linux, and the `dhat-heap`/`alloc-profile` features
  swap in profiling allocators.
- `src/launch.rs`: the command line, and the activation request a second
  launch hands to the running Echo (`WM_COPYDATA` on Windows, the activation
  socket on Linux).
- `src/storage_roots.rs`: every Echo-owned config, data, cache, log and
  runtime path (see Guard scripts).
- `src/diagnostics/`: opt-in measurement: allocation and heap profiling,
  tracing and log-file setup (`profiling.rs`), the FPS profiler, startup
  markers and `--demo` mode. Each is inert unless its environment switch,
  cargo feature or command-line flag enables it.
- `src/bench/`: benchmark hooks that ship in every build because the perf
  rigs measure the distributed binary: the isolated-profile receipt, the
  live-channel workload, the UI fixture and the no-send guard.
- `src/log.rs` (log categories and redaction), `src/theme/` (colors, design
  tokens, fonts), `src/utils/` (clipboard, URL opening, window helpers such
  as always-on-top, atomic files), and the platform activation and tray
  modules.

## Cross-file flows

- **Message ingress.** IRC processing (tokenize, filters, highlights) runs on
  one Tokio task, stores the row in the backend buffer, then emits
  `ChannelEvent`s. `src/state/chat_observer.rs` queues them per channel
  (bounded at 4,096 events; overflow forces a snapshot refresh). The polling
  coordinator drains every dirty channel on the UI thread through
  `ChatBackend::process_observer_events`, which coalesces `NewMessage`s into
  `ChatState`'s shared snapshot (`crates/echo-core/src/chat_snapshot.rs`),
  whose unchanged rows, day dividers included, keep their `Arc` from one
  publish to the next. Each split's `ChatView` then syncs its
  `CanvasMessageList`; a split in a hidden tab skips these syncs and takes
  the latest snapshot in one sync when it is shown, prewarmed from a tab
  hover, targeted by a message jump, or every 30 s from EchoApp's pending-UI
  pass, which bounds how long it keeps rows its channel has evicted
  (`ChatView::catch_up_hidden_split`).
  While a split follows live chat, paced reveal
  (`echo_core::reveal_pacer`) holds the newest rows back; a sync whose
  visible rows are the shown ones, row for row by pointer, keeps the list the
  canvas has. Appended rows reach the views as `ChatStateEvent::Added` only:
  `ChatState` does not notify for them, because every `ChatView` render reads
  it and the notify would draw the window for a held row too. The canvas
  applies an append, a history prepend, and a drop of
  rows from the front with or without an append (a rotation at the buffer
  cap, or front rows removed) incrementally (`painter/message_delta.rs`),
  shifting its row-index state (prepared paint rows, emote-preload, embed,
  static-image, lookahead and landing ranges, stale-layout scan cursor) to the
  rows' new indices, so the next frame reuses the rows still shown and scans
  only the new ones; any other shape rebuilds its model. Rows appended by
  these paths wait for their heights until `update_layouts`' pending-row pass,
  and every path keeps the rows already waiting.
- **Duplicate-channel splits** share one `ChatState`. Each split owns its own
  `CanvasMessageList` (scroll, selection, width-dependent layout) keyed by a
  stable `SplitId`. Split-specific actions carry the source `SplitId`
  (`find_open_split_target` in `src/app.rs`); channel-only actions resolve to
  the tab's active split.
- **Special splits.** A layout leaf can hold a value that is no Twitch login
  (`echo_core::channel_identity`). A Watching leaf resolves to the channel open
  in the browser. Whispers and Mentions show feeds of Echo's own and have no
  Twitch room behind them (`is_feed_channel`): they are not joined, polled,
  logged or preloaded, and neither channel actions nor the stream overlay start
  from them. Whispers has a message buffer like a channel. Mentions has none:
  `visible_channel_messages` reads the rows Activity keeps (`GLOBAL_MENTIONS`
  in `irc/connection/activity.rs`), and whatever changes those rows tells the
  feed's observers with `notify_mentions_changed`, or sends them the new row.
  Its canvas (`lists_many_channels`) starts each row with the row's channel and
  takes the target of every click, reply and moderation action from the row
  (`row_target`), without a source split, so it lands in whichever split shows
  that channel, a Watching split that follows it included
  (`find_open_tab_showing`), else in the channel's popup window. Its scroll map
  marks search results only, since every row is a highlight. A row that arrived
  this session keeps the emotes it came with; rows restored from disk are parsed
  as they load, again once a split shows them, and again when their channel's
  history has loaded.
- **Split filters.** A saved filter rule with `split_only` set applies only to
  the splits whose layout leaf lists its id (`SplitNode::Leaf::filters`), and
  each of those shows only the rows all its filters match. Channel filters run
  on the message as it arrives; split filters run on the stored rows
  (`backend/split_filters.rs`), so rows carry the facts they cannot otherwise
  answer (`MessageFlags::filter_facts`), and a rule that reads something only
  the arriving event has is refused when saved. `ChatView` filters the shared
  snapshot before paced reveal and the deleted-message projection
  (`echo_core::filtered_rows`), so scrolling, markers, copy, the pacer and the
  unread boundary all work on the rows the split shows; the channel's list and
  every other split of it stay as they are, and a split without filters passes
  the snapshot through untouched. A filtered split keeps matching rows after
  the channel's buffer has dropped them, up to the same number of rows, and
  marks or drops those itself when a moderator removes them
  (`ChannelEvent::RowsRemoved`, announced after the drain's last append with the
  rows that followed the removal) or their sender is blocked. It does not mark
  its channel's mentions read, a tab that shows a channel only through filters
  is marked unread only for rows they match, the docked search bar and picking a
  reply target with the keyboard go through the rows the split shows (the search
  dialog searches whole channels), and a message jump prefers a split that shows
  the message. `EchoApp::sync_split_filters` applies edited rules and detaches
  deleted ones.
- **Wake loops are per canvas** (`canvas_renderer/painter/wake.rs`): an
  animation waker that sleeps until that split's next visible frame change or
  emote-modifier step and skips the notify when the visible-frame signature is
  unchanged, an
  async-layout waker, an image-load waker keyed on a visible-image readiness
  signature, and a width-stabilization waker that renders once more after a
  pending width-bucket change settles. A canvas repaints only when one of
  these, input, or a model change notifies it. A view that notifies itself
  during its own render is only redrawn on the next frame something else
  causes, so the canvas asks for its next frame with
  `window.request_animation_frame()` instead: each smooth-scroll step, and
  a settle frame after a render that rebuilt visible rows or moved the
  scroll target (capped at `MAX_CONSECUTIVE_SETTLE_FRAMES` in a row).
  "Animate only while Echo is focused" (`src/managers/animation_focus.rs`)
  holds the playback clock every animation picks its frame from
  (`animation_playback_time_ms`) and ends the animation wakers; the refresh
  on refocus starts them again. An open stream overlay counts as focus: it is
  watched while another app is in front. Cache ages use the clock that never
  stops.
- **Animation patching.** An animation tick patches the new emote or
  name-paint frame into the already presented scene
  (`Window::patch_animated_image` in the fork) instead of redrawing the
  window; a full repaint happens only when visible animated content has no
  patchable slot. The patched frame is presented whole without redrawing any
  view; `ECHO_PRESENT_DIRTY_RECTS=1` presents only its dirty rectangles, which
  measured dearer. `ECHO_ANIMATION_PATCH=0` turns patching off. The top
  bar's logo pulse (`components/logo.rs`) is a GPUI timed SVG transformation:
  the window advances its alpha in the presented scene, at most 20 times a
  second, without rendering a view, and presents those frames whole alongside
  the patched ones. It runs only while Echo is disconnected or reconnecting, or
  a mention or whisper is unread; a connected logo holds still, because a
  pulse keeps the window presenting for as long as it runs.
- **Frames on demand (Windows).** The fork's vsync thread sends a window a
  `WM_PAINT` only when GPUI has frame demand for it (a dirty view, a
  next-frame callback, a patched frame waiting to be presented, a running
  scene animation) or the backend needs one (resize, restore, show,
  activation, a deferred draw, device recovery, a touchpad gesture). A frame
  the inactive-window cap or a scene animation's interval defers is held
  until it is due instead of retried every vsync. Every second each visible
  window gets a safety frame, so a demand source that bypasses GPUI's
  notify/`request_animation_frame`/patch paths shows up as an update in
  one-second steps rather than never; anything that changes on screen must go
  through one of those paths. `ECHO_FRAME_DEMAND_GATING=0` restores a frame
  request on every vsync. Details: `docs/GPUI_FORK.md`, "Frames on demand on
  Windows".
- **Async layout** (`canvas_renderer/async_layout.rs`) is one process-wide
  bounded queue (1,024 jobs, 2-6 workers) shared by all splits, fenced by a
  per-split generation/epoch so stale jobs are discarded rather than
  published.
- **Rows paint on the direct canvas** unless their `ElementRenderPlan`
  (`painter/element_render.rs`) needs a GPUI element fallback (animations
  still loading, SVG, inline boxes, replies, embeds, uploads, deleted rows).
  The render aggregate log reports the fallback reasons.
- **Overlay image readiness.** The image loader calls
  `components::overlays::notify_image_loaded` and
  `notify_animation_refilled`, which bump one generation counter
  (`overlays/image_ready.rs`). The app and the two emote-picker hosts each
  call `take_image_ready` with their own `ImageReadyConsumer`, so each of
  them repaints once per new generation regardless of polling order.
- **Split header actions and the pinned message.** `HeaderActionPlan`
  (`components/chat/chat_header_renderer.rs`) decides the header's actions
  from the split's width: chatters, add split and close move into the
  ellipsis menu by `HeaderWidthBand`; the mark of a filtered split,
  the MOD chip (never on a feed), `Shared N` and `Edit` stay while the row has room and give way
  first; the pin toggle stays in
  every band whenever the channel has a pin and is never in a menu. Its unit
  tests check that the row fits with the pin at every width down to the
  120px minimum split. The pin comes from `backend/pinned_chat.rs`, which
  only the broadcaster or a moderator of the channel can load (Twitch's
  `GET /helix/chat/pins`); other accounts get no pin and see no toggle.
  `/pin`, `/unpin`, the message menu's pin entries and the bubble's unpin
  button change it through `commands/helix.rs`, which then reloads the
  cached pin instead of waiting for it to expire. The
  header button, the collapsed-header capsule's pin segment and the bubble's
  close button all flip the same split-local dismissal in `SplitPane`, and
  `pinned_chat_bubble_max_width` (`components/chat/chat_pane.rs`) is the one
  answer to whether the bubble shows, which `app.rs` uses to reserve the
  pinned strip above the chat. A collapsed header shows the bubble too, in
  the strip beside the capsule; in a split too narrow for it the toggle
  stays, with the pin in its tooltip, and toggles nothing. A narrow bubble
  drops its unpin button first, then expand; the close button always fits.
  The polling
  coordinator's `refresh_pinned_chat` refetches the active tab's pins on the
  stream-info cadence and repaints when the pin cache version changes, so a
  pin set or removed in an idle chat still reaches its header.
- **Split dividers.** Dragging a divider adjusts the split ratios through
  `TabState::adjust_ratio` (`crates/echo-core/src/tab_state.rs`), which
  respects each pane's minimum size and leaves a locked tab unchanged.
- **Adding and moving splits.** Holding Ctrl+Alt shows a "+" band along the
  cross-axis edges of every split container (above and below a row of
  splits, left and right of a column) and along all four edges of the tab,
  plus the hovered split's own add buttons and move handle. Clicking a band
  inserts an empty split spanning that container's edge
  (`TabState::insert_placeholder_split_at_container_edge`); while a split is
  dragged the same bands are drop targets
  (`TabState::move_split_to_container_edge`), ahead of the per-split zones,
  once the pointer has left the dragged split (the bands lie over its own
  header, where a release must stay a no-op).
  `layout_edge_bands` (`src/managers/split_layout_manager.rs`) lays the
  bands out from the painted leaf bounds: nested bands sit inside their
  ancestors' bands, never overlap, and thin out or disappear in small
  containers. They paint as one absolute layer over the split tree, so the
  chord never changes a pane's size, and a locked tab shows none.
- **Side tab column.** With "Tab placement" on Left or Right the tab bar
  renders a vertical list (`tab_bar_renderer/column.rs`) from the same tab
  models, shell and handlers as the strip. `TabBarRenderer::prepare` resolves
  the column for the frame and `EchoApp::render` lays the splits and the
  unified composer out in the width left beside it; window-space consumers
  (edge bands, drop zones, menus) follow because they read painted bounds, and
  anything that assumes content starts at the window's left edge must read
  `TabBarRenderer::column`. The width and the collapsed state are layout state
  saved on release (`set_tab_column_layout`); the window-level drag tracker
  follows the edge, as it does for split dividers. The list builds only the
  rows that show, so `prepare` holds a row being renamed in view: unmounting
  its focused field would commit the title.
- **Moving a split to another tab.** The split menu's "Move to tab…" and a
  drop on a tab or the new-tab button both end in
  `AppState::move_split_to_tab`, which takes the layout leaf with its
  `SplitId` (`move_split_between_tabs` in `crates/echo-core/src/tab_state.rs`)
  so everything keyed by the id or saved on the leaf goes with it. The tab
  bar gets no pointer events under the drag shield, so the drop target comes
  from the painted tab bounds (`TabBarRenderer::split_drop_at`) and the shield
  paints it. The drag never switches tabs itself: `cancel_stale_pointer_drags`
  ends a drag whose tab is no longer the active one.

## Native windows

Every Echo-owned native window opens through
`components::ui::open_native_window` (`src/components/ui/native_window_root.rs`),
which wraps the view in `NativeWindowRoot`: it installs the bounded, shared
URI image cache at the window's outermost element and reports the window's
activation. It also marks every window frame as secondary before its view
renders; the main window's `EchoApp::render` switches the frame back with
`begin_main_window_frame`, so popouts never call
`begin_secondary_window_frame` themselves. `scripts/check-native-window-roots.ps1` keeps an explicit list of the files
allowed to call it. Popouts that exist at most once (the emote picker, user
card, media inspector, debug and streamer-overlay windows) keep their open
flag, window handle and pending-open state in a static
`components::ui::SingletonWindow` (`src/components/ui/singleton_window.rs`).
When the stored handle has gone stale, the popout runs its close bookkeeping
and opens a new window.

A channel popup (`src/components/chat/channel_popup.rs`) hosts a chat canvas
under a `SplitId` that no tab holds, and keeps the few overlays that canvas
needs in its own window: the global tooltip, and a `ContextMenu` opened when
`ContextMenuState::owner_window` names the popup. Its composer is the split
composer: the popup owns a `ChatInputRenderer` and an `Autocomplete` and
implements `ComposerHost`, so its draft, caret, reply and completions are apart
from the main window's, while the sent messages Up recalls are shared
(`SentMessages`). Its emote button opens the picker popout, and it asks before
an upload in its own window. Send results, upload links, composer menu edits
and picked emotes name the composer's `SplitId`, and `pending_ui_work.rs` hands
them to the popup with that id (`popup_with_composer`). Keys the composer
leaves run the hotkeys that concern the popup's own chat and composer
(`channel_popup/hotkeys.rs`); those for tabs, splits, panels and dialogs do
nothing in a popup. Replies, mentions and
text inserts from chat carry the `SplitId` too; `pending_ui_work.rs` tries the
tabs first and then the popup. Threads, link prompts and other
dialogs draw in the main window, so whatever opens one from a popout also calls
`components::ui::bring_main_window_forward`, which also shows a main window
that is in the tray. A clicked desktop notification goes to a tab that shows
its message, else to the channel's popup (`show_in_open_popup`), else to a tab
whose filters hide the message, and opens a new tab only when none of them
exists.

The stream overlay (`src/components/streamer_overlay/window.rs`) hosts
`ChatView::new_overlay`: the same rows as a split, drawn without a fill, a
scroll map or any pointer, wheel or keyboard input
(`CanvasMessageList::set_overlay_surface`), always following live chat. That
canvas hides removed rows, the deletion notices that quote them
(`ChatMessage::reported_deletion_id`) and the parent text above a reply to a
removed message, whatever the deleted-message setting is. The channel may hold
neither that message nor a notice about it, so the overlay also listens to the
removal itself (`ChannelEvent::RowsRemoved`). It also leaves out rows with
something Twitch tells only moderators (`MessageFlags::is_moderators_only`:
a moderation row once EventSub has reported the action, AutoMod holds,
warnings and the like) and the mark of a monitored or restricted chatter.
Streamer mode does not decide this, because it masks such rows only as they
arrive. Rows meant only for the person using Echo stay out as well
(`MessageFlags::is_private`): upload results, which can hold a deletion link,
command feedback, connection status, errors, and the copy of a whisper that
every channel gets. `SystemRow::new` and `add_system_message` make private rows;
what happened in the channel itself is added with `add_public_system_message` or
`is_private: false`. `ChatMessage::stays_off_stream` is the one rule for all of
these, and such a row does not wake a faded overlay either (`NewestRow`).
`AppState::set_overlay_channel` keeps the channel joined and at full retention
while no tab shows it. It shows the channel through the filters of the split it
was opened from (`OverlayTarget`) and applies edits to those rules itself.
Opened from a Watching split, it shows the watched
channel and moves with it (`follow_watching_channel`). Its text size is a `LayoutMode` value
(`canvas_renderer/layout_mode.rs`), entered while the canvas shapes and paints,
so its layouts and a split's never mix. The idle fade is one opacity on the window's root
element, and the window reads settings events itself, because nothing else
redraws it in a quiet channel. A press moves the window, or
resizes it within 8 px of an edge; it reopens on the display it was left on
(`utils::free_window_placement`), unlike popouts, which follow the main window.

The media inspector (the "Image preview" window opened from a link card's
image) does not use the URI image cache: it shows the card's image at full
resolution, which the chat image caches never keep. `cache/inspector_image.rs`
downloads the best rendition the link offers (the original behind a known
thumbnail URL family, `echo_link_core::full_size_image_candidates`, then the
card's own image URL) through the link-preview fetch policy, and
`echo_media_cache::full_resolution` decodes it under its own bounds (16384 px
per source axis and 256 MiB of decoder allocation; the shown bitmap at most
8192 px per axis and 32 Mi pixels, plus half-size copies the window paints from
when it shows the image smaller). Every reduction is an integer box filter that
allocates only its output, and the source is dropped once its reduced copy
exists, so one decode peaks at the decoded source plus one shown-size RGBA copy:
at most 384 MiB for a still (measured 383 MiB for an 8192x8192 PNG) and about
224 MiB for an animation, besides the compressed body. The window holds that one
image, outside the chat's budgets, and releases it when it closes or shows
another.

## Design boundaries

1. **Channel state owns messages once.** Duplicate views of a channel don't
   parse, fetch or store it again; each keeps its own scroll, selection,
   focus and width-dependent layout. Immutable layouts are shared across
   views only when their full cache identity agrees.
2. **A split owns presentation demand.** A stable `SplitId` survives moves
   and resizes. Visibility, width, scale, visible media and the next due
   deadline belong to the split.
3. **Scheduling follows demand.** Hidden canvases unregister their wakers
   and skip snapshot syncs;
   foreground, unfocused-visible, hidden and minimized windows keep distinct
   policies.
4. **Static layout and dynamic playback stay separate.** Shaped text, source
   ranges, row geometry and hitboxes survive animation-only changes; dynamic
   frames, name paints, selection and hover keep their paint order.
5. **Memory is admitted and retired by owner.** Source bytes, decoded frames,
   `RenderImage`s, layout bytes, URI media and atlas allocations are
   accounted separately (`crates/echo-cache-policy/src/budget.rs`,
   `src/cache/loader.rs`).
6. **The application shell reacts to shell changes.** Geometry, tabs,
   metadata, overlays and input rebuild their own state; chat and animation
   activity avoid unnecessary ancestor work.

When a trace points at a GPUI or driver bottleneck, reproduce it with
`tools/gpui-scene-bench` in a real native window before changing the fork.

## Renderer invariants

- **Async layout lifecycle.** A rejected job (queue full) restores the prior
  status and falls back to synchronous layout for visible rows. An older
  layout identity or generation never publishes over, or removes, a newer
  in-flight entry. Closing a split cancels its queued work without
  publishing orphaned results and releases every admitted-job count.
- **Logical text order.** Mixed right-to-left and left-to-right content keeps
  its logical `source_text`; copy and selection follow logical order, and
  shaping owns visual order (`text_shaping.rs`).
- **Remembered media sizes.** `src/cache/native_sizes.rs` keeps up to 16,384
  decoded image sizes by URL hash (persisted, no expiry) so first layouts
  after a restart match the decoded media. A decode whose size differs from
  the remembered one must relay out every resident row that used the old
  size, in every split.

## Manual renderer checks

Some behavior can only be confirmed in a running native window. After
renderer changes, check the relevant items:

- kerning-heavy text, mixed emoji and text, and emote-heavy lines with emote
  spacing on and off;
- mixed-direction copy and drag selection; double-click word and
  triple-click message selection next to emotes and emoji;
- long URL, CJK and emoji-cluster wrapping at several widths, and width
  changes during a rapid resize;
- selection and hitboxes after scrolling, and the selection/viewport anchor
  at the history cap and after a burst of moderation deletions while scrolled
  up;
- mention, selection, text and image paint-layer order;
- no username shift when the badge set arrives on a cold start;
- two monitors with different DPI: each window uses its own scale, and
  moving between monitors relays out once;
- moderation-mode buttons in a narrow split wrap, with continuation lines
  indented past them;
- reply-context rows at Compact, Normal and Cozy density and at font scale
  0.5 and 2.0: the reply line sits closer to its own message than to the one
  above, and clicking it still jumps to the parent;
- with the message height limit on, a long message ends in an ellipsis on its
  last line at any width; clicking it opens the message in that split only,
  dragging or triple-clicking still copies the hidden text, and a search or
  reply jump lands on the opened message;
- with history fading on, plain, reply and animated-emote rows from before the
  connection fade alike, and an animating emote stays faded between frames;
- message deletions and chat clears with the same channel open in two
  splits, one of them hidden;
- signed in as a moderator, on a channel with a pinned message: the header's
  pin button shows at every split width down to the narrowest, in both
  header heights, beside hide header and never in the split menu; it hides
  and shows the bubble, its accent glyph still marks the pin while hidden,
  and with the header collapsed the capsule's pin segment does the same;
- tabs on the left and on the right, with more tabs than fit: the list scrolls,
  a dragged tab reorders and reaches tabs past either end, a dragged split
  drops on a tab and on the new-tab button, the edge resizes and collapses the
  column, renaming opens a collapsed one, and edge bands, menus, the emote
  picker and the unified composer stay beside it; the active tab stays in view
  when a shortcut moves it or the window gets shorter, the wheel cannot scroll
  a row out while it is being renamed, and a column squeezed by a narrow
  window returns to its width when the window widens;
- the same busy channel in two splits, one with a split filter: only that one
  narrows, its rows stay after the other has rotated them out, and jumping to
  a message, copying and scrolling back work in both, also after a restart and
  after moving the split;
- in a channel you moderate: pin a message from its menu (your own and the
  broadcaster's too), see the bubble change at once, unpin it from the
  bubble and from the menu, and check that a channel you do not moderate
  offers neither.

## UI primitives

New buttons, chips and empty states use the builders in
`src/components/ui/primitives/`, re-exported from `components::ui`:

- `Button` (`Button::new`, `Button::icon_only`, `Button::square`): variants
  Primary, Secondary, Ghost and Danger; sizes Xs/Sm/Md/Lg from
  `Sizes::CONTROL_*` (22/24/28/32px); an optional leading `icons/*.svg`;
  `.expanded(..)` for a button that opens a panel or menu and `.toggled(..)`
  for an on/off button (both show the accent wash and report the state to
  assistive technology); `.surface(..)` names the surface it sits on for its
  focus ring. Activation is `ButtonExt`'s (completed click, Enter/Space, the
  accessibility Click action, tab stop); `on_accessible_activate_if(false, ..)`
  builds the disabled form (announced as disabled, not a tab stop, no hover),
  and `disabled_tab_stop()` the same for a button that is only waiting, so it
  keeps keyboard focus while its own request runs.
  The button owns its hover, pressed and focus styles and exposes only
  `Styled`, children and a few interactive methods; other styles set on it
  override the variant's.
- `chip` (non-interactive: no pointer, no hover; a chip that may outgrow its
  row opts into an ellipsis with `.flex_shrink_1().min_w_0()`), `count_pill`
  and `chip_button`, in the tones Neutral, Accent, Live, Success and Warning,
  their text qualified against the tone's washes (`colors::chip_foreground`).
- `EmptyState`: a monochrome icon, title, optional subtitle and action.

Every state colour comes from `theme::colors` (`primary_control`,
`secondary_control`, `ghost_control`, `danger_control`, `selected_control`,
`disabled_control`, `focus_ring_color`), each contrast-tested on Light, Dark
and Midnight. `PressToClick`'s opacity fade remains the pressed style of
hand-built controls; the primitives replace it with their own pressed fill,
since GPUI keeps one `.active(..)` style per element.

## Settings UI conventions

- Settings has seven pages (General, Appearance, Chat, Highlights &
  notifications, Moderation & filters, Links & media, Shortcuts & commands)
  plus a separate Advanced page. Only live diagnostics require developer
  mode.
- Each page leads with a short primary group. Secondary preferences sit in at
  most one disclosure per group, as its last row. Expanded sections use small
  headings rather than nested disclosures; collections show summary rows and
  open their editors for Add/Edit.
- Search targets stable per-control IDs and opens the disclosures it needs.
  Revealing a setting through search never enables a feature or developer
  mode, and clearing the search restores the previous state.
- Navigation is a two-level tree of pages and scroll anchors, defined once in
  `src/components/settings/settings_navigation.rs`. The sidebar order is
  `PAGE_ORDER`. Retired pages and anchors survive only as the `LEGACY_*`
  alias tables (`LEGACY_SLUGS` and the `LEGACY_*_SUBSECTIONS` lists), which
  share their search keywords with the current pages through named
  `*_KEYWORDS` constants.
- Keep `settings.json` keys and format stable, and keep legacy page/anchor
  aliases working when navigation changes. `AppSettings::default()` is the
  one source of `settings.json` defaults: `AppSettings` is a
  `#[serde(default)]` container, and its only field-level defaults are
  migration markers that let a load tell a missing field from a default one.
- The settings UI reads and writes `crate::backend::settings` directly; it is
  the documented exception to reaching the backend through
  `src/backend/bridge/`.
- Build pages from the primitives re-exported by
  `src/components/settings/widgets.rs`; the code lives in one file per
  widget family under `src/components/settings/widgets/` (`rows.rs`,
  `switches.rs`, `select.rs`, `disclosure.rs`, `groups.rs`, `color_editor/`)
  (`setting_row`, `setting_toggle_row`, `setting_compact_row`,
  `labelled_toggle`, `settings_disclosure`, `settings_summary_disclosure`,
  `settings_select`, `settings_menu_button`, `settings_group`). Disclosure
  state lives in `SettingsSurface::disclosure_state`
  (`src/components/settings/settings_surface.rs`); it lasts for the open
  settings session and is never saved.
- Sections and widgets are generic over the view that hosts them. The modal and
  the popout are one view type, `SettingsHost`
  (`src/components/settings/settings_host.rs`); a second host type would
  compile all of them again. For the same reason a widget called from many
  places boxes its callback in a thin generic wrapper and builds its elements
  in an inner function that does not name the callback type.
- A section editor that keeps per-host state registers its cleanup in
  `sections::release_host_editor_state` and `release_hidden_page_inputs`
  (`src/components/settings/sections/mod.rs`): the first runs when a settings
  surface closes, the second releases the inputs of pages that are no longer
  on screen. Colour editors release their per-host state through
  `widgets::release_color_editors_for_host`, called next to
  `release_host_editor_state`.

## Guard scripts

This is the complete list of repository guards. Run the relevant one after
touching the area it guards; those with a self-test take `-SelfTest`
(`--self-test` for shell scripts).

- `scripts/check-native-window-roots.ps1` (self-test): every Echo native window
  must open through `components::ui::open_native_window`, which installs the
  shared, bounded URI image cache at the window root. Update the script's
  caller list when adding a window.
- `scripts/check-storage-roots.ps1` and `.sh` (self-test): every
  config, data and cache path must go through `src/storage_roots.rs`, so
  that `ECHO_BENCH_PROFILE_ROOT` can isolate all of Echo's state. OS-external
  discovery (for example OBS and Discord logs) stays outside the profile and
  is skipped while it is active. The Linux suite runs the shell version.
- `scripts/check-linux-test-inventory.sh`: the reviewed test, contract-tool and
  doctest baseline in `scripts/linux-test-inventory.tsv`, plus the
  `gpui::test` shadowing guard ([LINUX_DEVELOPMENT.md](LINUX_DEVELOPMENT.md)).
  Run by every Linux test mode.
- `scripts/check-ui-literals.ps1` (self-test): a ratchet on literal colors,
  spacing, radii and text sizes in `src/components`, and on GPUI's rem-based
  text helpers (`.text_xs()`, `.text_sm()` and the rest) anywhere in `src`;
  counts may only fall below `scripts/ui-literals-baseline.txt`. Use
  `theme::colors` and `theme::tokens` instead (text sizes are
  `.text_size(px(FontSize::..))`: the helpers resolve against a 16px rem, not
  the token scale), and rerun with `-UpdateBaseline` after removing literals.
- `scripts/check-gpui-cursor-state.ps1`: compiles the GPUI fork's Windows cursor
  handlers against stubbed Win32 boundaries
  ([GPUI_FORK.md](GPUI_FORK.md), cursor ownership). Run it after changing that
  patch.

## Workspace members

- `crates/echo-*`: extracted crates. Most are GPUI-free domain and policy
  crates: `echo-core` (messages, the message buffer and chat snapshot,
  deduplication, channel observers and lifecycle, tab and workspace layout
  state, filter expressions, rule patterns, hotkeys, OAuth token sanitizing,
  custom-command triggers, notification truncation, the slot resolver, and the
  `ECHO_*` switch parsing in `echo_core::env`), `echo-text-core`,
  `echo-emote-core`, `echo-cosmetics-core`, `echo-link-core` (link types and
  the image-uploader policy), `echo-autocomplete-core`, `echo-cache-policy`
  (budgets, stats, preload plans, the loaded-URL dedup registry) and
  `echo-render-core` (height tree, bidi, animation timing). Two depend on
  GPUI: `echo-media-cache` (decoded-image, animation-frame and disk layers,
  the deferred sprite-atlas release queue, the picker's visible-media sets)
  and `echo-chat-render` (layout model, hit testing, selection, paint-layer
  order, width bucketing, RTL hit mapping, line buffering, font metrics, the
  7TV name-paint recipe, text-run interning). Unit tests concentrate here.
  Small root modules under `src/backend/` and `src/cache/` re-export some of
  these crates under their `crate::backend::...` and `crate::cache::...`
  paths; renderer code imports `echo-chat-render` and `echo-render-core`
  directly. `echo_core::badge_key` holds the badge-key helpers, and
  `HotkeyAction` implements `Display` and `FromStr`.
- **Ports.** Where extracted code needs a root lookup, the crate exposes an
  `install_*` fn-pointer port whose default is the standalone behaviour (an
  emote-map miss, the default emoji style, nothing persisted or retained, no
  prefetch), so a crate run standalone, as in tests and tools, degrades
  rather than guesses. `echo-core` lists its ports and their fallbacks in its
  `lib.rs` docs. `main.rs` binds them at startup: `log::init` and
  `state::install_domain_ports` (log categories, the watched channel, emote
  preferences, the animation clock, message-buffer ports), then
  `install_render_ports()` (`echo-chat-render`'s `ports.rs`). The slot
  resolver's ports are bound by `backend::bridge::init::initialize`,
  `echo_media_cache`'s by the loader's disk- and frame-layer initializers,
  the whispers-channel predicate by the channel lifecycle manager's first
  use, and the text-run font families by `theme::fonts`.
- `tools/*`: standalone binaries (`*-check`, `*-bench`) whose package name
  equals the directory name, so `cargo run -p <dir>` runs any of them. Each
  `main.rs` opens with a doc line naming its kind, and
  `scripts/linux-test-targets.tsv` classifies every binary as `contract`
  (deterministic, no arguments, asserts only, no timing), `fixture`,
  `runtime`, `benchmark` or `helper`. Checks print `fixture,<name>,pass` rows
  through the shared `tools/check-support` library. Many tools compile real
  Echo source through `#[path = "../../../src/..."]` next to hand-written
  stubs of the surrounding modules, so changing a signature in `src/` can
  break a tool's stubs. Tools compile in the workspace gates; the Linux test
  script runs the contract tools. `tools/echo-update-core` is the Windows
  update installation and rollback library shared by Echo and the
  `echo-version` helper.
- Shared dependency versions, including the pinned Zed revision of `gpui`,
  `gpui_platform` and `reqwest_client`, live in the root `Cargo.toml`'s
  `[workspace.dependencies]`; members inherit them with
  `<name>.workspace = true`.
- `benches/`: Criterion benchmarks (Rust code, part of the root package).
- `benchmarks/`: data for the benchmark scripts, not code: replay and render
  fixtures under `benchmarks/fixtures/` and the default, uncommitted run output
  under `benchmarks/results/` ([BENCHMARKING.md](BENCHMARKING.md)).
- `scripts/`: the Linux test harness, the guards above, GPUI fork setup, and the
  benchmark scripts under `scripts/bench/`.
