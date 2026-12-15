<!--
SPDX-FileCopyrightText: 2026 OpenCabinet contributors
SPDX-License-Identifier: CC-BY-SA-4.0
-->

# Installing OpenCabinet Review

Download the installer for your computer from the
[releases page](https://github.com/OpenCabinet/opencabinet/releases): the
release named "OpenCabinet Review" with the highest version.

| Computer | File |
| --- | --- |
| Windows 10 or 11 | `OpenCabinet-Review-<version>-windows-x64.exe` |
| Mac, Apple silicon or Intel, macOS 11 or later | `OpenCabinet-Review-<version>-macos-universal.dmg` |

You install Review once. After that it keeps itself up to date (see
[Updates](#updates)).

## Windows

1. Open the `.exe`. Windows may show "Windows protected your PC", because
   the installer is not signed yet: choose **More info → Run anyway**.
2. Review installs for you alone, without administrator rights, and opens.
   It is in the Start menu and on the desktop, and under **Open with** for
   PDF files, without taking over the program that opens them now.

To uninstall it, use **Settings → Apps → Installed apps → OpenCabinet
Review → Uninstall**.

## Mac

1. Open the `.dmg` and drag **OpenCabinet Review** onto **Applications**.
   Open it from Applications, not from the disk image, or it cannot update
   itself.
2. The first time, macOS says it cannot check the app for malicious
   software, because the project does not pay for Apple's signing yet.
   Close that message, then allow Review once:
   - **macOS 15 (Sequoia) or later:** open **System Settings → Privacy &
     Security**, scroll to "OpenCabinet Review was blocked", and press
     **Open Anyway**. Confirm with your password.
   - **macOS 14 or earlier:** Control-click the app in Applications, choose
     **Open**, then **Open** again.

   macOS remembers the choice; updates do not ask again.

To uninstall it, drag it from Applications to the Trash.

## Updates

Each time it opens, Review asks GitHub whether there is a newer version.
If there is, it downloads it in the background: usually only what changed
since your version, a few megabytes, not the whole program. When the
download is done, a **Restart to update** button appears at the bottom of
the window. Press it, or keep working: the update is put in place the next
time Review opens. Changes you have not saved are asked about first, as
when you close Review.

A test version (a "beta") receives the betas after it and the final
version; a final version receives only final versions.

- **Help → Check for updates** looks at once and says what it found.
- **Help → Stop looking for updates on opening** turns the check off, for
  computers without internet or a shop that prefers to update by hand. The
  choice is kept. **Check for updates** still works when asked.

The check sends GitHub what any web page visit sends (your address and
that it is Review asking); nothing about your drawings.
