## Library

- **A synchronize's warnings join the import report instead of replacing it:** `import_report::record` raised the imported count to the number of photos with warnings and replaced the report, so a sync that added nothing but read three sidecars reported "Photos imported: 3" and lost the last import's list. The sync's report (`Report::for_sync`, exact count) is folded into the existing one (`absorb`: counts add, same-reason groups gain the photos they lack).
