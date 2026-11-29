## Library

- **A shared backup folder keeps each library's newest backups:** when two libraries backed up into one folder within the same second, a later backup could take the name a pruned one had freed and then be pruned itself as the "oldest", keeping an older backup instead. A new backup now always takes a name after every one already used for that time, and backups made in one second are pruned in the order they were made (`-10` after `-9`).
