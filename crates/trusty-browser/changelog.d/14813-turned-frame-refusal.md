Fixed

- On a page attached to an Architect panel message, a click by position is refused with `NotAllowedOnAttachedPage` before any press when it hits a rotated, skewed or mirrored frame that holds a frame of another site anywhere in it, or a frame of another site in a closed shadow root. Before, the press could land on the other site (#14813)
