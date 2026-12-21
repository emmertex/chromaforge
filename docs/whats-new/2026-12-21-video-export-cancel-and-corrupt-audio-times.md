### Cancel works during the sound of a ProRes export; a corrupt sound time stamp no longer mutes a clip
- Cancel stops an export to MOV (ProRes) while it is still writing the clip's sound, as it already did for MP4, instead of running on until the sound reached its size limit.
- A clip whose sound blocks carry a corrupt time stamp (more than an hour ahead of the playhead) plays on in step instead of waiting out that silence.
