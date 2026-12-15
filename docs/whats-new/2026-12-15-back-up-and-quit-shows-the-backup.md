### Back Up and Quit shows the backup while it is made, and can stop it
- When a backup is due as you quit, **Back Up and Quit** now builds it before the window closes, in a card that shows how much has been copied (then how much has been checked) and has a **Cancel**. Cancelling stops the backup, keeps nothing of it, and asks again. Before, the window closed first and the backup ran after it, where nothing could show it or stop it.
- If the backup can't be made, the card says why and offers **Try Again**, **Quit Anyway** or **Cancel**.
- While a backup is built the library holds still: background work (scans, imports) waits, and a command that would change the library says a backup is being made.
- The backup button in Library Settings and the catalog menu still make the backup at once and wait for it.
