# Bunny and Size 0.6.0

Stable release for **Windows 11 x64** and **Ubuntu x86_64**. It brings together
everything added and fixed since 0.5.0.

## Search

- **Redesigned screen**: criteria visible at a glance, in sections (name and
  location, size, dates, owner, Windows attributes). Hide them to give the
  results the whole space.
- **Multi-criteria search**: up to eight conditions, joined by "All" or "At
  least one", each reversible, and up to three groups. Missing information is
  reported: the search is then marked partial, with no false results.
- **Dates**: ready-made periods, a calendar or a typed date. Dates are shown in
  local time, to the minute.
- **Results in a table**: clicking a header sorts every match, not only the
  current page.
- **Saved searches**: save, apply, replace and delete named searches, which the
  command line can also replay.
- Find **long paths** and **empty items** in one click.

## Understand your storage

- **Breakdown** by file type, extension, age or owner, as a pie chart and bars.
- **Evolution**: keep two measurements of the same folder and see which folders
  explain the change.
- **Map** by levels with 3D relief, selectable and sortable columns, and name or
  path filters that recalculate sizes and the map.
- **Owners** shown by name, with no prior setting.
- **Partial scans**: the cause and the unread folders are listed.

## Duplicates

- A file deleted, locked or changed during comparison no longer discards its
  whole group: only that file is set aside and reported.
- Fewer reads on large files: those that differ at the start or the end are no
  longer read in full.
- Numbered groups, kept after a cancellation; each error gives its folder and
  its reason.

## Exports and reports

- Search and duplicate results as CSV, JSON Lines or Excel workbooks.
- Usage, evolution and comparison reports as PDF, HTML or Excel, or printed. PDF
  and printing use a local Edge, Chrome or Chromium.
- Map and breakdown as SVG images.

## Command line

- **Scheduled scans**: `schedule run` chains the measurement, statistics, export
  of a saved search and comparison with the previous run. `schedule install`
  prepares a Windows Task Scheduler task or a systemd timer; nothing is created
  without `--apply`.
- `cache residues` finds temporary files left by an abrupt stop.

## Reliability

- An internal error in background work no longer closes the application, and the
  scan can be started again.
- On Windows, a FAT32 USB drive can also be scanned from its root (`E:\`). It
  was previously reported as access denied by mistake.
- The application uses less CPU when idle.
- On an almost full volume, scans start with a reduced budget. The working
  folder can be changed without restarting.
- **Saved measures** no longer fails beyond 128 automatic scans.

## Good to know

- A cancelled scan starts again from the beginning; resuming is planned for 0.7.
- Windows attributes are known for a local scan of the current session. A saved
  measurement reopened offline may not contain them.
- At the default window size, scroll the criteria to see the whole row of search
  buttons.
- Scheduling is done on the command line; there is no assistant in the window.
- The Windows executables are unsigned: a SmartScreen warning is possible. The
  application requires the
  [x64 Microsoft Visual C++ runtime](https://aka.ms/vc14/vc_redist.x64.exe).
- After a language change, the message about working folder leftovers may stay in
  the previous language. A fix is planned for 0.7.
- In duplicates, **Details** may count a refused folder without naming it. A fix
  is planned for 0.7.
- If a drive becomes unavailable and then returns, **Retry** clears the error
  without restarting the scan: click **Scan**. A fix is planned for 0.7.
- Network shares were tested again on Windows only.
- The Synology and Dropbox connectors planned for 0.6 are postponed to 0.7.
