### A damaged Olympus compressed raw can no longer stall or exhaust memory on import

- A compressed Olympus ORF whose header claimed a huge picture but whose data was only a few dozen bytes made Chromaforge reserve about 2 GB and spend tens of seconds decoding nothing. Such a file is now refused straight away with "ORF compressed data is too short for the image".
