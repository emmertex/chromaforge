### One place-names reader for the Map and Library
- The Map module and Fill Location from GPS used separate copies of the GeoNames reader. They now share
  one (`crates/geo`), with the hardening only the Library copy had: size-capped files and archives, long names cut
  short, and malformed lines skipped. Towns far north and south (Svalbard, for example) are now found, because
  the search widens as degrees of longitude shrink.
- The Map's Download Place Names button now uses the Library's download. It runs in the background, shows in the
  activity list, can be cancelled, and always saves to the settings folder. Agents: `map.geonamesDownload` starts
  `metadata.downloadPlaceNames` and no longer accepts `dataset` or `base`. `map.reverseGeocode` reports `distance`.
