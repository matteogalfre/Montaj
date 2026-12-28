<div align="center">
  <img src="assets/montaj/icon.svg" width="140" height="140" alt="Montaj icon">
  <h1>Montaj for Android</h1>
  <p>A video editor for your phone that stays smooth with the 4K videos the phone films.</p>

  <img alt="License" src="https://img.shields.io/badge/license-AGPL--3.0-CBF53F?style=flat-square">
  <img alt="Android" src="https://img.shields.io/badge/platform-Android%208+-CBF53F?style=flat-square">
</div>

Montaj is a modified version of [Concat](https://github.com/jub0t/Concat), the open source editor by Jareer Abdullah. I made it for my own phone, a Galaxy S24+, where 4K clips made the preview stutter and the phone run hot. It isn't an official Concat build and the Concat project has nothing to do with it: if something breaks here, please [report it here](https://github.com/matteogalfre/Montaj/issues).

## Download

[<img src="https://raw.githubusercontent.com/ImranR98/Obtainium/main/assets/graphics/badge_obtainium.png" alt="Get it on Obtainium" height="60">](https://apps.obtainium.imranr.dev/redirect?r=obtainium://add/https://github.com/matteogalfre/Montaj)
[<img src="https://raw.githubusercontent.com/Kunzisoft/Github-badge/main/get-it-on-github.png" alt="Get it on GitHub" height="60">](https://github.com/matteogalfre/Montaj/releases/latest)

Android 8 or newer, arm64 phones. So far it has only been tried on a Galaxy S24+.

## What changed from Concat

These changes were made in December 2026, on top of Concat 0.2.14.

- [x] **Smooth 4K preview:** the phone's video chip hands its pictures straight to the graphics chip, with no conversion when you import. On the S24+, a 4K 60 clip plays at a steady 30 pictures a second
- [x] **Automatic montage:** pick your videos and a song, and get a project already cut to the beat, ready to change
- [x] **Rhythm panel:** cut a clip on the beat, or line your clips up with it
- [x] **Speed curves:** slow down and speed up inside a clip, with ready made curves
- [x] **Person cutout** made on the phone, in the preview and the export
- [x] **Share from the gallery** straight into a new project or an existing one
- [x] **Deleting a project frees its space:** the copies of its videos go too, unless another project uses them
- [x] A name and an icon of its own

Exports always use your original files, never the preview.

**Good to know**

- Cutting a person out takes a while: about a minute for a 25 second clip, once per clip.
- Above 3x speed, the preview drops pictures. The export doesn't.
- HDR and 10 bit videos still get a light copy when you import them, and haven't been tried yet.

## Building it

The Android app is in [`android-native`](android-native/README.md), over the Rust engine in `src`. That README explains the setup. The desktop app is still in the tree, as Concat made it, but I don't build it or publish it.

## License

[AGPL-3.0-or-later](LICENSE), like Concat, which is copyright 2026 Jareer Abdullah. Other software it includes is listed in [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md). The Concat name and logo belong to their owner, see [TRADEMARK.md](TRADEMARK.md).
