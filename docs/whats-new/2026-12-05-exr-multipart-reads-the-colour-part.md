### OpenEXR
- A multipart EXR whose first part is a depth or other non-colour part now opens from its colour part, at that part's size, with its alpha and its sample depth; before, the colour part was read into a buffer sized for the first part.
