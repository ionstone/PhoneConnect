# PhoneConnect

<img src="app/icons/128x128@2x.png" width="104" alt="PhoneConnect app icon">

Make and take your Android phone's calls on your Mac. Dial, answer and hang up
from the Mac, and talk through its microphone and speakers or a headset. Your
calls still go through the phone's own SIM and carrier.

<p align="center">
  <img src="docs/images/main.png" width="48%" alt="Favorites and recent calls beside the keypad">
  <img src="docs/images/profile.png" width="48%" alt="Contact details with phone numbers and call actions">
  <img src="docs/images/call.png" width="48%" alt="A call in progress with its audio on the Mac">
  <img src="docs/images/settings.png" width="48%" alt="Settings for the paired phone and Mac call audio">
</p>

## What it does

- **Controls calls over Bluetooth**, with nothing to install on the phone: dial
  from the keypad or your keyboard, redial, answer, decline, hang up, send
  keypad tones, hold, and handle a waiting call. It shows caller ID, signal and
  battery, notifies you about incoming and missed calls, and keeps a call
  history.
- **Puts the call's audio on the Mac**: you hear the caller on the Mac, and the
  Mac's microphone goes into the call. The audio reaches the phone over a USB
  cable, the same Wi-Fi network, the phone's hotspot, or Tailscale, and starts
  by itself when a call connects.
- **Reads phone conversations and sends SMS** over the phone connection selected in Settings.
  Browse recent texts, reply, or start a conversation from a contact or phone number.
- **Stays out of the way**: closing the window keeps PhoneConnect in the menu
  bar, so calls still come through.

## How it works

PhoneConnect connects to the phone as a Bluetooth hands-free device, the way a
car kit does. That carries all the call controls. macOS refuses the Bluetooth
voice link for this role (it answers `kIOReturnUnsupported`), so the audio takes
a different route.

For audio, PhoneConnect uses adb, Android's debugging connection. When a call
starts, it copies a small helper to the phone and runs it with the permissions
adb has, which is how scrcpy runs its server. The helper captures the caller's
voice and plays the Mac's microphone into the call through Android's
call-redirection audio path (Android 13 and later). adb carries this the same
way over a cable, Wi-Fi, a hotspot or a VPN. Nothing is installed on the phone.

## What you need

- **A Mac** with Bluetooth and macOS 13 or later. Developed and tested on macOS 26.
- **An Android phone.** Any phone with Bluetooth calling works for call control.
  For call audio on the Mac, the phone needs Android 13 or later and an audio
  system that supports call redirection. So far this is tested on an iQOO 15
  (Snapdragon, Android 16); **Check phone** in Settings tells you about yours.
- **For call audio, contact sync, and SMS:** USB debugging turned on, and adb on the Mac
  (`brew install android-platform-tools`).
- **Optional:** [Tailscale](https://tailscale.com) on both, to use call audio
  from any network.

## Install

Pre-built downloads aren't published yet, so [build it from
source](#building-from-source). Then move `PhoneConnect.app` to Applications and
open it.

## Set up

### 1. Pair the phone

1. Pair the phone in **System Settings › Bluetooth**.
2. Open PhoneConnect and allow Bluetooth when macOS asks. It connects to the
   phone as a hands-free device.
3. If calls don't show up on the Mac, open the Mac's entry in the phone's
   Bluetooth settings and make sure **Calls** (or **Phone calls**) is on.

That's enough to control calls; the conversation itself stays on the phone.

### 2. Turn on call audio

1. On the phone, turn on USB debugging: **Settings › About phone**, tap the
   build number seven times, then **Developer options › USB debugging**.
2. On the Mac, install adb: `brew install android-platform-tools`.
3. Connect the phone with a USB cable. When it asks **Allow USB debugging?**,
   tick **Always allow from this computer** and tap **Allow**.
4. In PhoneConnect, open **Settings › Mac Call Audio**, switch it on,
   choose how to reach the phone, and press **Check phone**.
5. On the first call, macOS asks for microphone access, and for local network
   access if you use a wireless connection. Allow both.

### Choosing a connection

| Option | Use it when | Good to know |
|---|---|---|
| **Automatic** | You want PhoneConnect to choose | Uses the cable when it's plugged in, otherwise the hotspot, a saved Wi-Fi address, then Tailscale. |
| **USB cable** | You're at your desk | Most reliable, lowest delay, and it charges the phone. |
| **Same Wi-Fi network** | The phone and Mac share a network | Press **Set up wireless** once with the cable plugged in, and again whenever the phone restarts. Some routers keep devices apart ("AP" or "client isolation"); use the hotspot or Tailscale there. |
| **The phone's hotspot** | You have no shared Wi-Fi | Join the phone's hotspot from the Mac's Wi-Fi menu. A Mac on wired internet keeps using it. Set up wireless with the cable after each phone restart. |
| **Tailscale** | You're anywhere, even on different networks | Install Tailscale on both and sign in to the same account. Set up wireless with the cable after each phone restart. There's a little more delay when Tailscale has to relay. |
| **An address I type** | Anything else that reaches the phone's adb port | For example another VPN's address, with port 5555 unless you changed it. |

**Set up wireless** makes the phone's adb also listen on Wi-Fi (port 5555)
until the phone restarts. The phone still has to approve each computer, but only
use this on networks you trust.

## Using it

- Dial with the keypad or by typing, and press Enter to call. You can also
  type a synced contact's name in **Keypad** and click the number you want to
  call. Press ⌘K to return to the keypad and ⌘F to search calls and contacts.
- In **Calls**, click a recent call to see its details or click the phone
  button to call back. The filter beside **Recents** shows missed calls.
- Click **Add Favorites** above Recents, or **Edit** if you already have
  favorites. Search by name or number and click a row to add or remove it.
  You can also use the star on a contact card.
- Click a favorite’s photo or initials to see their details. The green phone
  button calls the saved number directly. Use the arrows or swipe horizontally
  to browse more favorites.
- In **Contacts**, click **Sync Contacts** to import your Android contacts
  using the connection selected in Settings. Names, phone numbers, email
  addresses, and available contact photos are saved on the Mac. PhoneConnect
  uses the higher-resolution phone photo when available. Click **Sync Contacts**
  again to refresh them. Matched contact names and photos
  appear on incoming calls and in **Recents**, including earlier calls.
- In **Messages**, select a conversation to reply or click **New Message** to
  enter a number. **Choose…** lets you search synced contacts and recent
  numbers. For a sender label with no reply number, **Text another number**
  opens the recipient picker. You can also use the message button on a contact card.
  The list refreshes when you return to Messages and every 10 seconds while it
  is visible. The latest 500 SMS and MMS records share the same conversation
  history. This includes RCS texts when the phone publishes a copy in its MMS
  history. Photos and other attachments appear as labels. **Send SMS** uses
  the phone’s default SMS SIM.
- For RCS, select the conversation and click **Open RCS chat**. PhoneConnect
  opens Google Messages on a separate Android display in a Mac window. Type
  there, check that the composer says **RCS message**, and press Send. For a
  new conversation, enter a number first. For groups and chats without a
  single phone number, **Choose RCS chat** opens the Google Messages chat list.
  This uses the same authorized adb connection and requires scrcpy 4.1 or
  later on the Mac (`brew install scrcpy`).
- For an incoming call, the window comes forward and macOS shows a
  notification. Answer or decline from the Mac or the phone.
- During a call: **Keypad** sends tones, **Hold** holds and resumes, **Mac
  audio** turns call audio on or off, and **End** hangs up.
- Calls made or answered on the phone keep their audio there until you
  switch to Mac audio during the call.
- **Use a headset.** PhoneConnect doesn't cancel echo yet, so with the Mac's own
  speakers the caller may hear themselves.

## Troubleshooting

| Problem | What to do |
|---|---|
| “No route to host” on a wireless connection | macOS is blocking local network access for whichever app started adb. Allow PhoneConnect in **System Settings › Privacy & Security › Local Network**, then press **Restart adb**. |
| “refused the connection” | Wi-Fi debugging switched off when the phone restarted. Plug in the cable and press **Set up wireless**. |
| “didn't answer” on Wi-Fi | The router may keep devices apart. Use the phone's hotspot or Tailscale. |
| “hasn't allowed this Mac” | Unlock the phone and accept the USB debugging prompt. |
| The caller can't hear you | The phone may not accept audio into calls. **Check phone** tells you. |
| You can't hear the caller | Check the speaker setting, and that the call screen says “Talking through this Mac”. |
| The caller hears you twice | The phone's own mic picks you up too. Keep the phone away, or try **Mute the phone's own microphone** (experimental). |
| Bluetooth won't connect | Turn Bluetooth off and on, on both devices. If that doesn't help, remove the phone and pair again. |

Click the list button next to Settings to open the **Log**. It shows Bluetooth
updates from the phone and the steps PhoneConnect takes to connect call audio.

## Privacy

- No accounts and no servers: everything stays on your Mac and phone. If you
  use Tailscale, it carries traffic between your own devices.
- Call history, synced contacts, and settings are in `~/Library/Application Support/dev.ionstone.phoneconnect/`,
  and logs are in `~/Library/Logs/dev.ionstone.phoneconnect/`. The log files leave
  out phone numbers and addresses.
- Favorite numbers are saved in the app’s local web storage on this Mac.
  Clearing call history leaves your favorites in place.
- Message history and unfinished texts stay in window memory on the Mac. Android
  keeps the phone’s message history.
- PhoneConnect doesn't record calls. Its call audio and contact sync helper files
  are in `/data/local/tmp/` on the phone.

## Building from source

You need Xcode Command Line Tools (`xcode-select --install`), Rust (via
[rustup](https://rustup.rs)), and Node.js 18 or later for the Tauri CLI.

```sh
git clone https://github.com/ionstone/PhoneConnect.git
cd PhoneConnect
npm install                  # the Tauri CLI
npm run build                # creates target/release/bundle/macos/PhoneConnect.app
cargo test --workspace
cargo clippy --workspace --all-targets
```

During development, `cargo run -p phoneconnect` starts the app straight from the
terminal. macOS then asks your terminal app, rather than PhoneConnect, for
Bluetooth and microphone access.

### The phone-side helper

The helper's Java source is in `android/helper/`. A prebuilt
`android/helper/phoneconnect-helper.jar` is committed and embedded into the app
at build time, so building the Mac app needs no Java. After changing the Java
code, run `scripts/build-android-helper.sh`. It needs JDK 17 or later and the
Android SDK's platform and build-tools; set `JAVA_HOME` and `ANDROID_HOME` if
the script can't find them.

### Checking a phone without the app

```sh
# Bluetooth hands-free: connect, read the phone's status, try the voice link.
cargo run -p hfp --example probe -- --audio --listen 60

# Call audio: connect the chosen way and report each step (audio flows during a call).
cargo run -p callaudio --example session -- automatic 30
```

### Project layout

| Path | What's there |
|---|---|
| `app/` | The Tauri app: the Bluetooth link and call state (`service.rs`), call audio (`audio.rs`), window commands, menu bar, settings and history |
| `ui/` | The window (HTML, CSS, JavaScript) |
| `crates/hfp/` | Bluetooth Hands-Free Profile, hands-free role, for macOS (IOBluetooth through objc2) |
| `crates/callaudio/` | adb, finding the phone, call-audio sessions, resampling and buffering |
| `android/helper/` | The phone-side helper, run with `app_process` |
| `scripts/` | Icon and helper build scripts |

### Shipping your own builds

- Use `npm run build` for the app or `npm run build -- --bundles app,dmg` for
  both the app and disk image. The build script replaces local home, Cargo and
  project paths in Rust source locations with generic paths. Running Tauri or
  Cargo directly bypasses this step.
- Builds are ad-hoc signed. For public downloads, sign them with a Developer ID
  and notarize them; Tauri reads `APPLE_SIGNING_IDENTITY`, `APPLE_ID`,
  `APPLE_PASSWORD` and `APPLE_TEAM_ID`.
- If you distribute a fork, change `identifier` in `app/tauri.conf.json`.
- adb isn't bundled. PhoneConnect looks for it in Homebrew, the Android SDK and
  your `PATH`, or wherever `PHONECONNECT_ADB` points.

## Known limits

- Call audio needs USB debugging: macOS won't carry it over Bluetooth for this role.
- Tested on one phone so far. Phones whose audio system lacks call redirection
  get call control only, or audio in one direction.
- No echo cancellation yet, so use a headset.
- The audio link is 16 kHz, about the quality of a normal phone call.
- Wireless adb switches off whenever the phone restarts.

## Roadmap

- The phone's call log over Bluetooth (PBAP)
- Reading and sending SMS over Bluetooth (MAP)
- Echo cancellation, so the Mac's built-in speakers work well
- An Android companion app for notifications, clipboard and files

## Contributing

Issues and pull requests are welcome. Please run the tests and Clippy first,
and say which phone and macOS version you tried.

## Licence

PhoneConnect is licensed under either of

- the [Apache License, Version 2.0](LICENSE-APACHE), or
- the [MIT License](LICENSE-MIT)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in PhoneConnect by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.

## Acknowledgements

- [jensb1/handsfree](https://github.com/jensb1/handsfree) documented that
  macOS 26 refuses the Bluetooth voice link for the hands-free role.
- [scrcpy](https://github.com/Genymobile/scrcpy) showed how to run code on the
  phone with adb's permissions, and its community explored putting audio into
  calls.
- In-app controls use [Material Design icons](https://fonts.google.com/icons) by Google,
  under the Apache License 2.0.
- Built with [Tauri](https://tauri.app), [objc2](https://github.com/madsmtm/objc2)
  and [cpal](https://github.com/RustAudio/cpal).
