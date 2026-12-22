# DualSense PS5

A mod for GTA VI on PC that makes a DualSense feel the way the game's PS5 version drives it. Made for the
Xbox Series build **1.0.2.1** of the game. It runs on the layers that play that build (VODKA, larp, VIctory,
darner).

## Do I need VODKA?

**No.** The mod finds the game in memory by itself and opens the DualSense by itself. It works with any PC layer
that runs the Xbox build 1.0.2.1 and loads `.dll` files from a `mods` folder before the game starts (VODKA,
larp/LarpCity, VIctory, darner).

Status: first release. All its tests pass, but it has not yet been tried in game on every layer. Look in
`dualsense-ps5.log` if something does not work.

## Requirements

- GTA VI, Xbox Series build 1.0.2.1 (PC), on a layer as above.
- A DualSense (or DualSense Edge), over USB or Bluetooth, on Windows 10 or 11.
- Nothing else: the C runtime is inside the DLL, so no Visual C++ Redistributable is needed.

## Features

- **Haptics.** The game's haptic sounds, which the PS5 version plays on the pad's actuators, play on your
  DualSense. This works over USB (through the pad's audio) and over Bluetooth.
- **PS5 feel.** The PS5's haptic strength, its band limit for the actuators and its engine haptics. Its rumble
  levels for shakes and impacts. The player 1 light. The haptics the game plays only on a PS5 (collisions, wheels
  and road surfaces, boats on water), while haptics stream to the pad (`haptics_layers`).
- **Speaker.** Phone, calls and the police radio come from the pad's speaker, as on the PS5. Over Bluetooth the
  sound is sent as Opus. `speaker_volume` in the ini turns it down. While Windows plays on headphones (a device
  whose type or name says headphones or headset), those sounds stay in the headphones and the pad's speaker is
  silent; switch Windows to speakers or a television and they go to the pad again, without a restart. Where
  Windows plays on SteelSeries Sonar, the device chosen in Sonar counts (its Classic mode). To find that device,
  the mod asks SteelSeries GG's own service on this computer (127.0.0.1) and nothing else; it makes no other
  network requests, and none at all when Sonar is not Windows' output.
- **Light bar and player lights.** The game's own PS5 light colours (police lights and the like) show first, and
  with the PS5 feel the bar is dark around them, as on a PS5 (`ps5_lightbar`; 0 leaves the bar to your layer).
  With `lightbar`, an indicator that is not on the PS5, the bar shows the game's state the rest of the time: health
  (or stamina), wanted level in police blue and red, stealth (yellow as someone grows suspicious, red when you are
  spotted) and fuel while you drive. The player lights under the touchpad show how full your magazine is, and your
  wanted stars over it. The game's state is read through [ViceHook](https://github.com/0x000NULL/vicehook); without
  it, only the game's own colours show.
- **Adaptive Speed Limiter** (off by default). The PS5's driving aid: with the gas held lightly, the car keeps
  to the road's speed limit.
- **Idle switch-off** (off by default). A pad on Bluetooth that nobody touched for `idle_timeout` minutes is
  switched off, as a PS5 does it ("Set Time Until Controllers Turn Off"). The PS button brings it back.
- **Controller disconnected** (off by default). With `report_disconnect` the game is told when the
  last DualSense goes away (switched off, out of battery, the idle switch-off), as a console tells it, so that it
  can pause with its own "controller disconnected" screen. Under larp's layers it never hears of that.

## Install

1. Put `dualsense-ps5.dll` and `dualsense-ps5.ini` in the game's `mods` folder (the one your layer loads mods from).
2. Nothing to turn off. With `haptics=1` the mod switches off VODKA's and larp's own DualSense haptics as it loads
   (`LARP_DS_HAPTICS=0`), so they play once. On another layer that has its own, turn those off.
3. Start the game. `mods\dualsense-ps5.log` lists each part and whether it was placed.

Settings are in `dualsense-ps5.ini`. Delete the DLL to uninstall.

## Known limits

- The game's Vibration & Haptics Strength is read on its way through the layer's hook of the game's settings
  (`game_vibration`): at 0 the haptics, and the layer's motors in them, are silent. VODKA and larp-more-better hook
  the settings; on a layer that does not, the setting is not read (the log says so): turn `haptics` off in the ini
  instead. Between 1 and 10 the game scales its haptics itself.
- The light bar and the player lights are the mod's (above), unless `ps5_lightbar` and `lightbar` are both off. With
  `lightbar` on they are sent again every three seconds, so a colour another program left on the pad goes: a remapper
  set to stop itself for the game may let go of the pad only once the game is up and leave its own colour behind. A
  program that goes on writing its colour while the game runs makes the bar flicker; stop it for the game. No report
  is sent again while the layer's motors run without a haptics stream, since it would end their rumble. With
  `lightbar` off the mod sends its lights only when they change.
- `report_disconnect` stands between the game and the layer's GameInput (the Xbox input API): it answers the
  game's import of `GameInputCreate`, passes the layer's device news on to the game's own callback, and while no
  DualSense is open reports every gamepad disconnected, with its status and its readings as a disconnected
  device's. VODKA gives the game one gamepad that never leaves, and larp-more-better replaces a pad that left with
  a stand-in for the keyboard at once, so without this the game always has a gamepad. What the game does once it
  has none is its own (this was written from the layers' sources and the API's documentation, without the game's
  code): tried in the game, it pauses with its own screen, as on a console. The game is told only after a
  DualSense was open and none has been for a second. While it is told so, the keyboard does not reach it through
  the layer's gamepad either; a press on the keyboard, the mouse or another pad gives the gamepads back within a
  quarter second, and so does a DualSense that is back. Where the log says `controller disconnect: not placed`,
  or that the game's input object was never seen, the game runs as without the switch.
- `idle_timeout` counts buttons, the D-pad, sticks, triggers and a finger on the touch pad, not the motion
  sensors, so a long cutscene watched without touching the pad counts as idle. It ends the pad's Bluetooth link
  through Windows (the way remappers switch a pad off), which needs the pad's address: where Windows gives
  none, or the pad's input cannot be read, the log says so and the pad stays on. A pad on a cable is left alone.
- A DualSense either rumbles or plays haptics, not both: rumble mode mutes the haptics and the speaker. While
  haptics stream, the mod takes the motors out of the layer's own reports as they go to the pad and plays them in
  the haptics instead, as a low hum on the left actuator (heavy motor) and a higher one on the right (light motor),
  as the PS5 mixes rumble into its haptics. With `rumble_synth=1` they sound as VODKA pull request 518 plays them
  instead: eased in and out, and over USB stepping back while the game's own haptics are loud. Trigger effects go through unchanged. The mod sees
  the reports through the `WriteFile` the layer's executable imports; a layer that writes to the pad some other
  way can still put it in rumble mode.
- Over a Bluetooth link that brings too few of the pad's input reports (`bluetooth_min_rate`, 100 a second), or
  whose input stops under the haptics stream three times, the pad keeps its own rumble: such a link cannot carry
  the stream as well, and the controls would drop out. The log says so. The first two seconds of a connection go
  to the count.
- larp-more-better loads mods after it has read its own settings, so the mod cannot switch its DualSense haptics
  off: turn them off in its launcher. From 0.7 it hooks its own pad speaker (USB only) into the game's routing at
  every start, whatever its settings say. The mod knows those hooks by their code and writes its own in their
  place, so the speaker is the mod's there too, over USB and Bluetooth; the log says when it did. The layer's
  own speaker then stays silent.
- Every hook checks the game code it replaces first. On another build, or where another mod already changed that
  code, that part is skipped and the log says so. The one exception is larp-more-better's pad speaker, above.

## For layer authors

The DLL exports these `extern "C" fn() -> u8` a layer can ask, through `GetModuleHandleW("dualsense-ps5.dll")` and
`GetProcAddress`:

- `dualsense_ps5_streaming`: haptics are streaming to a pad, over USB or Bluetooth. Nothing to do: the mod
  already plays your motors in the haptics.
- `dualsense_ps5_playing`: always 0 since 1.0.3 (it used to ask you to still your motors while haptics sounded).
  `dualsense_ps5_bt_streaming` and `dualsense_ps5_bt_playing` are 1.0.0's names for these two.
- `dualsense_ps5_feel`: the PS5 feel is on. On the PS5, the light bar is dark until the game sets a colour.
- `dualsense_ps5_lights`: 1 since 1.1.0. The mod drives the light bar and the player lights, the game's own PS5
  colours included, and writes them into your DualSense reports as they go out. Leave them alone. 0 with
  `ps5_lightbar` and `lightbar` both off: the light bar is yours (the player 1 light of the PS5 feel stays the mod's).

## Build

`cargo build --release` (Rust 1.88+, MSVC). The DLL is `target\release\dualsense_ps5.dll`. Rename it to
`dualsense-ps5.dll`.

## Credits and licence

GPL-3.0-or-later (LICENSE).

- Haptics port: lobomfz, VIctory-xmem#273. Bluetooth haptics, speaker and the standalone mod: StuartVoid.
- PS5 feel, engine haptics, rumble levels, speed limiter and speaker routing: ported from
  [DualSense PS5 Parity 1.3](https://github.com/Chris346logo/dualsense-ps5-parity) (GPL-3.0-or-later).
- Light bar indicator: ported from [DualSense Lightbar Indicator](https://git.gtahub.st/rdtg/dualsense-lightbar-indicator)
  0.1.0 by RDTG (GPL-3.0). The game's own light effects: lobomfz, VIctory-xmem#273.
- The rumble voices of `rumble_synth` and the Bluetooth link check: VODKA pull request 518 (swad231), from
  larpcity/larp pull requests 1909 and 3351 (GPL-3.0).
- Police radio on the speaker and the PS5's haptics layers: larpcity/larp pull request 3116 (a-elkaim, GPL-3.0); the
  layers by way of VODKA pull request 518 (swad231).
- Haptics layers, rumble voices, Bluetooth link check, `game_vibration`, the speaker under larp-more-better 0.7,
  `ps5_lightbar`, the idle switch-off and `report_disconnect`: felix-297 (pull request 1).
- The speaker kept against the layer's audio settings: after
  [yadavsachinX's fork](https://github.com/yadavsachinX/dualsense-vodkaEnhanced) (GPL-3.0).
- Bluetooth speaker report: [DS5Dongle](https://github.com/awalol/DS5Dongle) (MIT).
- The layout of the pad's input reports (`idle_timeout`): read from the Linux kernel's `hid-playstation` driver.
  The idle switch-off ends the Bluetooth link as controller remappers do (`IOCTL_BTH_DISCONNECT_DEVICE`). No code
  was copied.
- `report_disconnect`: written from the public `GameInput.h` and from how VODKA and larp-more-better serve that API
  to the game (`gameinput.rs`, `prepare.rs`; GPL-3.0). No code was copied.
- Bluetooth haptics report layout: Sdore's research in [SAxense](https://apps.sdore.me/SAxense). No code was copied.
- libopus 1.5.2 (Xiph.Org, BSD-3-Clause, `third-party/opus-1.5.2/COPYING`).
