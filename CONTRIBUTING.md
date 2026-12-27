# Contributing

Thank you for looking. VDEE is young, and the most useful thing you can bring is a PC that is not mine.

## What helps most

- **A run on other hardware.** AMD and Intel cards, laptops with two cards, more than one screen, HDR, Windows 10. Say what worked, too; a short "works on my RX 7600, driver 26.x" in an issue is worth a lot.
- **Numbers from your PC.** `.\tools\cost.ps1 vdee` prints one line. Please add the processor, the card and what was being recorded.
- **A bug with steps.** What you did, what you saw, what you expected. A video that will not play is fine to attach if nothing private is in it.

Never paste your webhook address into an issue. Anybody who has it can post in your channel.

## Building and testing

You need Rust 1.94 or newer with the MSVC toolchain, and the Windows SDK, which comes with the "Desktop development with C++" part of the Visual Studio Build Tools.

```powershell
cargo build --release
cargo test
```

The tests do not open a window, press a key or touch your settings. A few of them use the graphics card.

## Changing the code

- **Measure before and after** if it runs while something is recorded. "Feels the same" is how recorders get heavy.
- **No new crates** unless there is no other way. At run time there is only Microsoft's `windows`, and that is on purpose.
- **Keep `unsafe` in the thin layers** next to Windows and the graphics driver. `mp4.rs`, `ring.rs`, `clip.rs` and `studio.rs` have none, and it should stay that way.
- **Words on the screen** are plain English a tired person understands: "Keeps what just happened", not "Persist replay buffer".
- Non-trivial logic comes with a test that fails when the logic breaks. The existing ones are at the end of each file.
- What you send in is under the [MIT licence](LICENSE), like everything else here.

Small pull requests get read first. For anything big, open an issue before you write it, so nobody works for nothing.
