## Fixes

- **Smart collections fail closed:** a rule the matcher can't read (a field this version doesn't know, an operator the field doesn't have, blank text, a yes/no, number or date that is none) made a "none of" group, or an "isn't", list every photo. A smart collection with such a rule now lists no photo, whatever its match, in the grid, the counts and the collections it is tested by; Edit Smart Collection still marks the rule.
