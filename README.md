<div align="center">

# Siphon

### You like SteelSeries Sonar. You don't like the thirteen processes that come with it.

Siphon is a lightweight, open source alternative to SteelSeries Sonar: a mixer, a real EQ and a clean mic for Windows 11.
One exe. No account. No RGB. Free, and the code is right here.

[**Download**](https://github.com/Kanorin-chan/siphon-audio-mixer/releases) · [Is it for you?](#before-you-switch) · [Set it up](#set-it-up) · [Build it](#build-it-yourself)

<img src="docs/img/mixer.png" alt="Siphon's mixer: Master, Game, Chat, Media, Aux and Mic, each with a fader for you and one for your stream" width="900">

</div>

## So, about Sonar

Sonar is good. I used it every day. Game, Chat and Media on their own faders, a proper parametric EQ, music into the mic: that is how PC audio should work. It's free, too.

Then I opened Task Manager.

All I wanted was an equalizer. I got a whole gaming suite, with tools for hardware I don't even own. So I built the part I actually used.

| Same PC, same earphone | SteelSeries GG with Sonar | Siphon |
|---|---|---|
| Processes | 13 | **2** (the second one only waits, in case the first one crashes) |
| Memory in Task Manager | about 620 MB | **about 70 MB**, with AI noise cancelling running |
| Delay added to games | about 39 ms | **none** in low latency mode (4 ms at worst), about 16 ms without |
| Different EQ for headphones and speakers | No, one per channel | **Yes, it switches with the output** |
| Open source | No | **Yes, MIT** |

<sub>Measured in December 2026 on one PC (Ryzen 7 7800X3D, Windows 11). GG does more than Sonar, and its numbers include all of it. The delay is from app to ear, with an earbud held against a microphone. Your numbers will differ.</sub>

### Hear the difference? See it.

I played the same click through all of them and recorded it with an earbud held against a microphone.

<img src="docs/img/waves.png" alt="Sound waves of the same click arriving at the ear: plain Windows after 73.0 ms, Sonar 37.2 ms later than that, Siphon 21.0 ms later, Siphon in low latency mode 4.0 ms earlier" width="900">

That is one run. Here are all three:

<img src="docs/img/delay.png" alt="Dot chart of the delay added to game sound compared with plain Windows, middle of three runs: Sonar 38.8 ms, Siphon 16.2 ms, Siphon in low latency mode minus 4.0 ms" width="900">

<sub>Runs with unfinished versions of Siphon are left out. To repeat it, close Siphon and use a debug build: `siphon air "<output>" "<microphone>" 0.2 <folder>`, then `python tools/wave_chart.py <folder>`. Sonar has to be installed and running.</sub>

## What you get

**An EQ that knows what you're listening on.** Bass that is right for headphones is wrong with a subwoofer. Siphon keeps one curve per channel *and per output*, and changes it when you switch.

<img src="docs/img/eq.png" alt="The equalizer page with ten numbered bands and a curve" width="900">

- **10 bands per channel**, six filter types, plus Bass, Voice and Treble sliders. Played side by side with the same settings, it lands within 0.03 dB of Sonar on Game and Chat, and 0.3 dB on Media.
- **Drag an app onto a channel.** It stays there next time.
- **Two mixes.** One for you, one for Discord or your stream. Yes, you can play music into your mic.
- **ChatMix, volume boost and Smart Volume.**
- **Your Sonar presets come along.** If Sonar is installed, Siphon reads your presets and favourites from it. It only reads, and changes nothing there.

**A mic chain that isn't an afterthought.** AI noise cancelling ([DeepFilterNet3](https://github.com/Rikorose/DeepFilterNet), running on your own CPU), noise gate, compressor, EQ, and echo removal that takes your speakers back out of your mic.

<img src="docs/img/mic.png" alt="The microphone page with equalizer, AI noise cancellation, compressor, noise reduction and noise gate" width="900">

**It tells you the truth.** The self check shows the device that is really playing, not the one you asked for, and who is listening to your mic right now.

<img src="docs/img/self-check.png" alt="The self check list, with a green, yellow or red mark for each part" width="900">

**It stays on your PC.** No account, no telemetry. It only goes online to look for a new version, when you click the button or switch on the daily check. Settings are files in `%LOCALAPPDATA%\siphon`.

## Before you switch

Lighter also means less. Stay with Sonar if you need any of these:

- **Spatial audio.** The switch is drawn, but it does nothing yet, and it says so.
- **Install and forget.** Sonar brings its own audio driver. Siphon has none, so it borrows virtual devices from Steam and VB-CABLE, and you set those up yourself.
- **Presets out of the box.** Siphon ships with none. You import yours from Sonar or draw your own.
- **Something proven.** It has run every day on exactly one PC: mine. Yours will find bugs mine didn't.

And know these:

- **No added delay is for games only.** Other apps get about 30 ms in low latency mode, measured twice. You won't notice it with music.
- **Low latency mode takes the output for itself.** Every app then has to go through Siphon. It places them for you.
- **The noise cancelling was never compared with Sonar's.** I can't tell you which one is better.
- **I haven't tested it with anti-cheat games.** Siphon puts nothing inside a game, it only uses Windows' own sound routing, but I can't promise what an anti-cheat thinks of that.
- **It moves apps with a Windows interface Microsoft never documented.** A Windows update could break it.
- **The exe isn't signed,** so Windows will warn you. It is about 65 MB, because the noise cancelling model is inside.

## Quick answers

**Is there a SteelSeries Sonar alternative that doesn't need the GG app?**
Yes, this one. Siphon does the mixer, the EQ and the mic without SteelSeries GG installed. It has no spatial audio yet.

**Do I need a SteelSeries headset?**
No. I don't own one either.

**Does it add delay to games?**
Not in low latency mode. Without it, about 16 ms, against about 39 ms for Sonar on the same PC.

**Can I play music into my mic on Discord?**
Yes. Discord gets its own mix, so you choose what your friends hear.

**Does it work on Windows 10?**
No, only Windows 11.

**Is it really free?**
Yes. MIT licence, no account, no telemetry.

## Set it up

You need **Windows 11**. Windows 10 is too old for grabbing the sound of a single app.

**1. Get the virtual devices**

| For | You need |
|---|---|
| Games, and low latency mode | `Steam Streaming Speakers`. Steam installs it, with `Steam Streaming Microphone`, the first time you stream from this PC with Remote Play. Without it, Siphon uses a second VB-CABLE, if you have one |
| All other apps | A `Realtek Digital Output` with nothing plugged in. If you have none, Siphon uses `Steam Streaming Microphone` instead |
| Others hearing your mix | [VB-CABLE](https://vb-audio.com/Cable/), or `Steam Streaming Microphone` if it isn't already used above |

No optical output? Then get VB-CABLE too, or there will be no virtual mic. VB-CABLE alone is not enough yet: without Steam's devices you also need an optical output. Setups with VB-CABLE haven't been tried on a real PC yet, so please [tell me how it goes](https://github.com/Kanorin-chan/siphon-audio-mixer/issues).

**2. Start it**

1. Close SteelSeries GG if it is running. Two programs moving the same apps will fight.
2. [**Download siphon.exe**](https://github.com/Kanorin-chan/siphon-audio-mixer/releases/latest/download/siphon.exe), open it and say yes to **Install Siphon?** It moves into its own folder, gets a Start menu entry and starts with Windows. Then you can delete the download. Say no to only run it from where it is.
3. Click the gear on **Master** and pick your output and microphone. Low latency is there too.
4. Drag your apps onto the channels.
5. Leave Discord and your other apps on **Default**, for the speaker and the microphone. Siphon becomes both while it runs. An app that names a speaker itself keeps it, and Siphon tells you when you try to move it.
6. Click the pulse icon at the top right. Anything that isn't working is on that list.

**Updates:** click the pulse icon, then **Check for updates**. Opening a newer download works too: it replaces the one you have and keeps your settings.

**3. Get rid of it**

Closing the window only hides it. **Quit** in the tray icon's menu gives every app, your default speaker and your default microphone back to Windows. If Siphon crashes, the second process does the same.

To remove it, open Windows' **Settings > Apps > Installed apps** and uninstall Siphon there. Your settings and presets stay in `%LOCALAPPDATA%\siphon` until you delete that folder.

## How it works

```
 Game  ----+
 Discord --+--> silent device       apps think this is your speaker
 Music ----+         |
                     v
      Game    Chat    Media    Aux        each with its own EQ
        |       |       |       |
        +-- your faders --------+--> limiter --> headphones or speakers
        +-- stream faders ------+--> limiter --> virtual mic --> Discord
                                          ^
 Your mic --> echo --> noise --> gate --> compressor --> EQ
```

Sonar does its work inside its own driver. Siphon is a normal program: it parks your apps on a device you can't hear, picks up their sound, and plays the result. No driver of mine means a bug of mine can't blue-screen your PC.

It is written in Rust, with [egui](https://github.com/emilk/egui) for the window. No browser inside.

## Build it yourself

Install [Rust](https://rustup.rs) 1.94 or newer and Visual Studio's C++ build tools, then:

```
git clone https://github.com/Kanorin-chan/siphon-audio-mixer
cd siphon-audio-mixer
cargo build --release
```

`cargo test` runs the tests. The first build takes a few minutes.

## Licence

[MIT](LICENSE). Use it, change it, share it. What it is built on is in [THIRD-PARTY.md](THIRD-PARTY.md).

Siphon is not made by, connected to or approved by SteelSeries, Valve or VB-Audio. Their names are used only to say what it works with.
