Fixed

- On a page attached to an Architect panel message, a click by position or on an element is refused with `NotAllowedOnAttachedPage` before any press when it is in a rotated, skewed or mirrored frame that holds a frame of another site anywhere in it, because the place of the click in there is not certain. A click by position on a frame of another site in a closed shadow root is refused too, and so is one that is more than 32 frames and shadow roots deep. Names of form fields cannot hide a turned frame. Before, the press could land on the other site (#14813)
