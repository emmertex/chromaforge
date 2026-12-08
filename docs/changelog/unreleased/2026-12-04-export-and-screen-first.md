## Performance

- **Export, import and the photo on screen come first:** the face scan, photo indexing and the focus-point reader pause while an export, an import or another batch of the user's runs, while a requested preview build runs, and while the photo on screen is being made. Every batch of an import now gets its previews (a batch that arrived while the previous one was building was dropped, so a 261-photo import built previews for 16). Requested preview builds wait while an export runs. A file renamed, moved or relinked during a preview build is built at its new path.
