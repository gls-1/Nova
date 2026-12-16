# Nova 0.2.18 • Windows test checklist

Start with a disposable folder containing a subfolder, two identical text files, a ZIP and files whose extensions sort before and after Folder, such as .bmp and .txt. Keep your normal file browser available during the test.

1. In List and Tree, sort by Type. Down puts folders first and Up puts them last. Switch to Name and Size and check that folders sort alongside files.
2. Right-click a file and choose New. Create a folder and a text document. Both should appear in the current directory. Try again on a folder and in a full list with no empty space.
3. Right-click empty space and choose More → Check for duplicates. Open Processes, then right-click the finished task for Details. Both matching files should be listed and remain untouched.
4. Drag a folder onto itself and drag a file back to its original breadcrumb. Expect no alert or new job. Move a test copy into a nested folder and undo. Attempt to move a folder into its child and check that Nova blocks it.
5. Start a large download from a trusted source. Hover over pause, click near the edge of the highlight and resume. Verify that the bar stays collapsed. Check the same control inside Processes.
6. Press F5 to reload the folder. When the queue is idle, use Restart to relaunch Nova. Repeat at 100% and 150% display scaling if available.
7. If you have a trusted Windows share, open Connected devices → + and enter its path. Confirm it opens and appears once in Quick access. Unpin it and check that the shared folder still exists.

## Reporting a problem

Include the Nova version shown under F1, Windows version, display scaling, active view, exact steps, expected and actual results, and any error text. For a file operation, record whether both source and destination still exist. Redact private names, server addresses and download links before sharing screenshots.

8. Open Settings from List. Adjust Grid size and save. Switch to Grid and verify the new size persists after restart.
9. Use + Download with a direct link. Test a blank filename, a custom name including its extension and a duplicate name. Confirm there is no second prompt and the original file stays intact.
10. Enter an invalid destination folder. Verify the form keeps the URL and filename while you correct the folder.

## Linux desktop checks

1. Launch the AppImage in a graphical session. Repeat with --appimage-extract-and-run. Confirm the flame appears on the window and the main directory opens.
2. Extract the portable archive to a directory whose name contains spaces. Run AppRun and open a file with its default application.
3. Use a temporary folder to check multi-selection, Trash, restore, and a cancelled copy. Test a download and restart with the queue idle.
4. Check both Wayland and X11 before promoting a prerelease.

## 0.2.18 review build

Check Nova menu hover contrast and right-click the sort row in all three views.

Verify the Settings scrollbar in a short window. It should sit near the right edge, clear of controls.

Hold Windows distribution pending investigation of a Defender alert. A screenshot showed Trojan:Win32/Bearfoos.A!ml. The affected file and hash have not been established. Do not restore or allow a quarantined file. The executable is unsigned. The included tests and hashes cannot establish a malware verdict.

- After security clearance, check menu readability in all themes and scroll Settings in a small window.
- On Windows NTFS, verify downloaded files retain Internet-origin metadata after download, copy and extraction. Other file systems may lack named stream support.
- Test interrupted downloads and HTTPS downgrade redirects. Test extracting a ZIP to a small disposable volume.
- Review dependency maintenance before release. The OSV snapshot flagged zip 2.6.1 advisories for automatic extraction, streaming and AES. Nova uses indexed members, validates paths, rejects links, creates files exclusively and does not enable ZIP AES. Track replacements for unmaintained chrono and ttf-parser. This was a targeted review, not an independent security certification.

## 0.2.15 regression checks

- Choose Rename other for a copy, move, rename, new document and download. Check the incoming file has the original name and existing versions retain their contents.
- Check the menu contrast in Nova and verify that both maintenance buttons align at the right edge.

## 0.2.14 regression checks

- Check that the theme picker lists Nova, Red, Blue, Green, Pink and Dark. A previous selection of the retired theme should load Nova.
- Compare the Suggestions and cache description text sizes with their neighboring labels.
- Place test photos in a folder and a child folder. Search for images, here and verify that only direct matches appear. Remove the qualifier to include indexed results.

## 0.2.13 regression checks

Use disposable files and a writable test directory.

- Create an existing text name twice. Verify the numbered copy and recover the replaced original from Trash.
- Move three files with two collisions. Compare both pairs, replace one and skip one. Repeat with Skip and Replace all. Check that a colliding folder stays intact.
- Choose a PDF URL and override the filename with a JPG. Verify that the suggestion changes and the path stays put until clicked.
- Test a known-length download larger than a small test volume. Check the warning and confirm the existing file remains intact.
- Save portable mode, restart, then clear cache while a transfer is queued. Verify that the queue survives, history clears and settings persist. Close Nova, move NovaData away and confirm the original profile returns.
- The update checker was removed in 0.2.16.

## 0.2.12 regression checks

- In List, right-click a PNG near each side and hover More, then Convert. Check that each menu opens beside the previous one. Try a narrower window to see the formats inside More.
- Rename a disposable file to another existing name. Try Cancel and Keep both. Confirm both files survive. Choose Replace and check that the earlier contents are recoverable from Trash under a numbered name.
- Check that a folder collision never offers Replace. Edit the destination file while the confirmation is open and make sure a changed size blocks replacement.

## Drag preview

In Grid, List and Tree, drag one file, then a group of ten. Look for the file name or “10 items” and check Ctrl shows Copy. Move to the window edges, hover over a folder until it opens, then release or press Escape. The preview should disappear without intercepting the drop.

## Nova Classic

- Check Settings → Appearance → Nova (default), then save and restart. Check folder colors and switch back to a saved theme.
- Start a search while indexing. Navigate to a result folder and confirm the spinner disappears. Wait for a new match in a second search and verify it can still appear while indexing.
- Download a direct URL with File name empty. Verify Nova derives the name from the link.
