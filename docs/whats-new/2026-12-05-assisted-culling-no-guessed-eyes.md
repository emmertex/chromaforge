### Assisted Culling no longer guesses at open eyes
- Without the face model (not downloaded, not in the build, or failing on a photo), Assisted Culling made up an Eyes Open reading from fixed parts of a stored face region and treated it as measured, which could move a photo's score by up to 0.15 and change its suggested star rating or flag. Eyes Open is now left unscored in that case.
- A photo whose measurements are not numbers (a damaged file) now gets no suggested stars, no flag and no score, instead of one star that **Apply Ratings** wrote as a real rating.
- A damaged file whose header claims a far larger height than its data no longer hangs Assisted Culling or the quality scan.
