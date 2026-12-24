### Plug-in permissions and FITS locations
- **Go Back** on the notice of an automatic plug-in update now keeps what you had allowed, as **Go Back** on the plug-in's page does.
- When an update asks to write to a folder you had allowed it only to read, the Plug-in Manager now says it can still read it, with **Revoke**.
- Clearing or changing a server you chose for a plug-in now also forgets the certificate and SSH host key you trusted for it.
- **Remove Location** and private places now look at every header of a FITS file, so a position written after the image no longer goes out with the copy.
- A FITS position written as a blank value is no longer treated as unreadable, which refused the export.
