### Publish: moving a service, and shared Immich renders
- Changing where a publish service publishes to (its Hard Drive folder, SFTP server or Immich account) now makes its photos read as not published at the new place. Before, they kept showing as published, and a re-publish or removal could replace or delete a file with the same name that was never the collection's. The files already published stay where they are.
- Immich publish no longer sends a render to Immich's trash while another album still lists it (two collections whose renders are identical share one file on the server).
