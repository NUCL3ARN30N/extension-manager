# Extension Manager

[![GitHub stars](https://img.shields.io/github/stars/NUCL3ARN30N/extension-manager?style=for-the-badge)](https://github.com/NUCL3ARN30N/extension-manager/stargazers)
[![GitHub forks](https://img.shields.io/github/forks/NUCL3ARN30N/extension-manager?style=for-the-badge)](https://github.com/NUCL3ARN30N/extension-manager/network/members)
[![GitHub issues](https://img.shields.io/github/issues/NUCL3ARN30N/extension-manager?style=for-the-badge)](https://github.com/NUCL3ARN30N/extension-manager/issues)
[![GitHub license](https://img.shields.io/github/license/NUCL3ARN30N/extension-manager?style=for-the-badge)](LICENSE)

![Rust](https://img.shields.io/badge/Rust-000000?style=for-the-badge&logo=rust&logoColor=white)
![Tauri](https://img.shields.io/badge/Tauri%202-24C8D8?style=for-the-badge&logo=tauri&logoColor=white)
![Chromium](https://img.shields.io/badge/Chromium-4285F4?style=for-the-badge&logo=googlechrome&logoColor=white)
![Firefox](https://img.shields.io/badge/Firefox-FF7139?style=for-the-badge&logo=firefoxbrowser&logoColor=white)
![Windows](https://img.shields.io/badge/Windows-0078D6?style=for-the-badge&logo=windows&logoColor=white)
![Linux](https://img.shields.io/badge/Linux-FCC624?style=for-the-badge&logo=linux&logoColor=black)

> Desktop app that installs browser extensions from GitHub releases and keeps them updated, for extensions that are not in the official stores

## Screenshots

| Extensions | Setup | Settings |
| :--------: | :---: | :------: |
| <img src="screenshots/extensions.png" alt="List of extensions with an available update" width="260"> | <img src="screenshots/setup.png" alt="Steps for adding an extension to a Chromium browser" width="260"> | <img src="screenshots/settings.png" alt="Settings with the storage folder, browsers and updates" width="260"> |

## Quick Start

Grab a build from the [releases page](https://github.com/NUCL3ARN30N/extension-manager/releases) and install it.

| File                                       | Build                                         |
| ------------------------------------------ | --------------------------------------------- |
| **`ExtensionManager_x.y.z_x64-setup.exe`** | Windows installer (per user, no admin needed) |
| **`ExtensionManager_x.y.z_x64.msi`**       | Windows MSI                                   |
| **`extension-manager_x.y.z_amd64.deb`**    | Debian/Ubuntu                                 |

Then paste the link to a GitHub repository, for example [NUCL3ARN30N/openinstreamtube](https://github.com/NUCL3ARN30N/openinstreamtube), press **Add** and follow the steps behind **Set up**.

## Browsers

How much the app can do by itself depends on the browser.

| Browser                                      | First setup                                                    | After an update                                                          |
| -------------------------------------------- | -------------------------------------------------------------- | ------------------------------------------------------------------------ |
| **Helium / Chromium** on Windows             | Installed directly. Confirm **Enable extension** once          | Nothing to do                                                            |
| **Chrome / Edge / Brave** and other Chromium | **Load unpacked** once in `chrome://extensions`                | Press reload on the extension or restart the browser                     |
| **Firefox**, add-on signed by Mozilla        | Open the `.xpi` in Firefox and confirm. It stays installed     | Open the new `.xpi`. Add-ons with their own update link update themselves |
| **Firefox**, unsigned add-on                 | **Load Temporary Add-on** in `about:debugging`                 | Load it again. Firefox removes it whenever it closes                     |

Direct installation offers the extension through the Windows registry (`HKCU\Software\Google\Chrome\Extensions`), as other desktop programs do. It applies to all profiles of the browser, and each asks once. Updates install as soon as the extension is idle, at the latest when the browser restarts. Chrome and Edge only accept extensions from their stores this way. Extensions you loaded by hand stay that way until you choose **Install directly**.

Firefox ESR, Developer Edition and Nightly can keep unsigned add-ons: set `xpinstall.signatures.required` to `false` in `about:config` and open the `.xpi` there.

## Features

| #  | Feature                    | Description                                                                                                                              |
| -- | -------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------- |
| 1  | **Updates from GitHub**    | Compares the files of the latest release, so rolling releases that keep the same tag (such as `latest`) are recognized too               |
| 2  | **Chromium and Firefox**   | Picks the right download for each browser                                                                                                |
| 3  | **Custom setup**           | Choose an older version, or follow the newest commit of a repository folder. See [Custom Setup](#custom-setup)                           |
| 4  | **On and off switches**    | Turn extensions on and off without opening the browser (Windows). See [On and Off](#on-and-off)                                          |
| 5  | **Storage folder**         | Choose where extensions are stored. Existing ones move along                                                                             |
| 6  | **Automatic checks**       | Hourly, daily, weekly or never. Updates can be installed right away                                                                      |
| 7  | **Start with Windows**     | Optionally starts when you sign in, also on Linux                                                                                        |
| 8  | **Runs in the background** | Optionally stays in the tray when you close the window and notifies you about updates                                                    |
| 9  | **Minimize to tray**       | Optionally hides the minimized window in the tray (Windows)                                                                              |
| 10 | **Checksums**              | Verifies the SHA-256 checksum that GitHub provides before installing anything                                                            |
| 11 | **Updates itself**         | Tells you about new versions of the app and installs them with one click, after verifying the checksum                                   |
| 12 | **Languages**              | English and German, following the system                                                                                                 |

Only add repositories you trust. The checksum shows that a download is intact, not that the extension is harmless.

## Custom Setup

The sliders button on an extension decides where it comes from.

| Source                 | What you get                                                                                                        |
| ---------------------- | ------------------------------------------------------------------------------------------------------------------- |
| **Release**            | The newest version (default), the newest including pre-releases, or a fixed older one that stays until you change it |
| **Repository folder**  | The newest commit of a folder, for projects whose code is ahead of their releases                                   |

- **Shortcut:** paste a link to a folder, such as `https://github.com/internetarchive/wayback-machine-webextension/tree/master/webextension`, to use that folder.
- **No releases:** if the releases contain no extension, the repository itself is used.
- **Several products:** if the latest release contains something else, older releases are searched for the extension.
- **Build command:** some repositories only contain code that has to be built. The app notices this and suggests a command such as `npm ci && npm run build`, which usually needs [Node.js](https://nodejs.org). It runs in a temporary copy of the repository, again for every update.

A build command runs the project's code on your computer. Only use it for projects you trust.

## On and Off

Browsers only let an extension turn others on and off. The power button on an extension therefore installs a small helper extension first, which you enable once in every browser profile. After that, every extension has a switch.

- **All profiles:** a switch applies to every profile with the helper. Profiles that are closed follow when they start.
- **Changes in the browser:** what you switch in `chrome://extensions` shows up in the app and stays.
- **Chrome and Edge:** load the helper by hand, as described in its dialog.
- **Access:** the helper has the permission to manage extensions, but only reads and switches those in your list. It talks to the app through the [native messaging](https://developer.chrome.com/docs/extensions/develop/concepts/native-messaging) of the browser and sends nothing over the network. Its code is in [src-tauri/helper](src-tauri/helper).

Turn it off in the settings under **Browsers** before you uninstall the app, which also removes the helper from the browser. A helper loaded by hand has to be removed there. Firefox does not offer this to extensions.

## Storage

Extensions are stored in `Browser Extensions` in your home folder until you pick another folder in the settings.

```
Browser Extensions/
└── owner/
    └── repository/
        ├── chromium/            the unpacked extension
        └── firefox/
            └── repository.xpi
```

Chromium identifies an extension loaded by hand by its folder. After changing the storage folder you have to load those again, and their settings start over. Directly installed extensions are not affected.

## Publishing an Extension

The manager reads the latest release and looks at the file names:

| Browser      | Picked in this order                                                                                          |
| ------------ | ------------------------------------------------------------------------------------------------------------- |
| **Chromium** | `.zip` with `chrome` or `chromium` in its name → `.crx` → other `.zip` → builds for one browser such as `edge` |
| **Firefox**  | `.xpi` → `.zip` with `firefox` or `gecko` in its name → other `.zip`                                            |

For Chromium, `mv3` builds win over `mv2` ones. Files with `beta`, `nightly` or similar in their name are only used if there is no regular one.

The `manifest.json` can be at the top of the archive or inside a folder. Files with `safari` in their name are skipped. Files with `source` or `src` are only used if they also name the browser and nothing better is there.

## Requirements

**Windows:** Windows 10/11 with WebView2 (ships with the OS)  
**Linux:** Debian/Ubuntu `.deb`  
**Server:** None — no data is collected, and the only requests go to GitHub (60 checks per hour without an account)  
**Build:** Rust and Node.js — `npm install`, then `npm run dev` to run locally or `npm run build` for a release build  
**Fonts:** Roboto Flex and Playfair Display (OFL 1.1), Material Symbols (Apache 2.0), all bundled  
**Homepage:** [genius-space.org](https://genius-space.org)

---

Badges from [envoy1084/awesome-badges](https://github.com/envoy1084/awesome-badges)
