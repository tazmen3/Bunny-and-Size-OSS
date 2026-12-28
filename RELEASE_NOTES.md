# Bunny and Size 0.7.0

Stable release for **Windows 11 x64** and **Ubuntu x86_64**. It adds Synology NAS
and Dropbox, lets you resume a cancelled scan, and fixes the defects reported in
0.6.0.

## New sources: Synology and Dropbox

Open both from **Extensions** or **Add a source**. Reading changes nothing: only
names and sizes are read, never the content of your files.

- **Synology (DSM)**: scans one shared folder, or every shared folder the account
  can see, without mounting them on the computer. The connection is encrypted. If
  the NAS certificate is not recognised, its fingerprint is shown and nothing is
  sent before you confirm it.
- **Dropbox**: scans the whole account or one folder. You give your consent in the
  browser, then paste the code it shows; the application never sees your password.
  On an account of 3,000 items, the scan took 3 seconds.
- **Offline**: the last inventory can be browsed without a connection. Unread
  folders are counted, and the first ones are named.
- **Remembered connection** in the system vault (Windows Credential Manager,
  KWallet or the keyring on Ubuntu): on request for Synology, always for Dropbox.
  You can erase it from the same window.

## Scanning

- **Resume a cancelled scan**: the **Resume** button reads only the remaining
  folders. If the source has changed in the meantime, resuming is refused and the
  partial result stays on screen.
- **On Ubuntu**, command-line scans are much faster when the system has many
  mounts, for example with snap packages: 1.7 s instead of 33 s for 197,000 items
  and 82 mounts.
- **Retry** starts the scan again once a drive or a share is back.

## Display

- **Several screens**: secondary windows open on the screen of the main window,
  no longer always on the primary screen.
- **Dates in local time**, to the second, in tables, saved measures and reports. A
  report states its time zone offset.
- A refused date or criterion clears the table: old results no longer stay under
  the error message.
- A language change also applies to the message about working folder leftovers and
  to the one shown after exporting results.

## Duplicates

- **Details** names each refused folder, up to 32 errors per read.
- Copies are numbered from 1 in each group.
- Searching for duplicates among results reports "Complete, based on the saved
  sizes" when everything was read, instead of incomplete coverage.

## Exports and reports

- **Excel reports**: sizes in bytes and file and folder counts are real numbers
  that can be added up.
- **Largest entries** ends with an "Other entries" line and their total size,
  instead of stopping at eight without saying so.
- **CSV**: accented characters are recognised when opened in a spreadsheet.
- **Map as SVG**: a name that is too long is shortened with "…"; the full name
  appears on hover.

## Command line

- When a network share is refused, the message names the location, the reason and
  what to do.
- Apostrophes and backslashes are displayed normally in messages.

## If a script reads your exports

- CSV files exported from the window start with a UTF-8 mark (BOM).
- In the CSV and Excel exports of duplicates, the `representative` column is
  replaced by `copy`, the copy number shown on screen.
- The JSON Lines format does not change. Dates in result exports remain in UTC.

## Good to know

- Synology and Dropbox inventories are browsed folder by folder, in their own
  window. The map, search, duplicates and reports do not apply to them yet.
- On Ubuntu, remembering a connection requires `libsecret` (package
  `libsecret-1-0`) and an unlocked vault. Dropbox cannot connect without a vault.
- **Forget on this computer** erases the Dropbox connection from the computer
  without withdrawing the access. To withdraw it, use **Revoke Dropbox access**.
- For a Dropbox team account, only the member folder is read, not the team space.
- Synology: totals depend on the rights of the account. A recycle bin it cannot
  read makes the result "Partial". Two-factor sign-in is supported but was not
  tried on a real NAS.
- Only one Synology connection and one Dropbox connection are remembered.
- A scan can be resumed only in the same session, before any other scan. Folders
  already read are not read again: the view shows when the scan was interrupted
  and resumed.
- A drive removed during a scan gives a "Partial" result, without saying that the
  drive is gone. Once it is back, click **Scan**.
- On Ubuntu, changing the scale of a screen while the application is open distorts
  the size of its window: restart the application.
- Windows attributes are known for a local scan of the current session. A saved
  measurement reopened offline may not contain them.
- Scheduling is done on the command line; there is no assistant in the window.
- The Windows executables are unsigned, and Windows marks files downloaded from the
  Internet: a SmartScreen warning is possible. To avoid it, check the SHA-256 of
  the ZIP, then, before extracting it, right-click it, choose **Properties**, tick
  **Unblock** and confirm with **OK**. Leave SmartScreen and your antivirus on.
- On Windows, the application requires the
  [x64 Microsoft Visual C++ runtime](https://aka.ms/vc14/vc_redist.x64.exe).
