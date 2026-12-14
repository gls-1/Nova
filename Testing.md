# Nova 0.2.9 • Windows test checklist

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
