## Library

- **A scan nothing was scored for has no score to read:** it was stored as score 0 with a Pending verdict, and the `qualityMin` / `qualityMax` filter, the `qualityScore` smart-collection rule and the Quality sort read the 0 as the worst score (`qualityMax: 20` matched it, against the command's own text). `QualityScan::has_score` is the one reading (a measured 0 is Rejected, never Pending, so the pair is unambiguous without a new stored field or a catalog format bump); the run summary gains `unscored`, counted within `pending`.
