## Fixes

- **Plug-in updates ignore build metadata:** an update feed listing the installed version with other build metadata (`1.3.0+rebuild` over `1.3.0`) offered it as an update, which then installed as a repair. The update feed now compares versions as the marketplace and the install check do, by semver precedence.
