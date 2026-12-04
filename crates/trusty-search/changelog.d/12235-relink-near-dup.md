Fixed

- The usearch re-link sweep now converges on an f16 index holding near-duplicate vectors. A key missing from its own top-10 self-search counts as a duplicate tie when every hit's stored vector is within one f16 step of its own (the step of the larger vector's largest component, about 1e-4 at embedding scale), not only on an exact match, so a group of more than 10 near-identical copies no longer re-inserts on every pass and warns "still stranded". Copies two or more steps away, and f32 or i8 indexes, still need an exact match, so a real strand is still re-linked (Refs #12235).
