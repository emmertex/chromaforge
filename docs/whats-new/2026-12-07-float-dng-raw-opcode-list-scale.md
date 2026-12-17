### Floating-point DNGs with a raw-value opcode list
- A floating-point DNG that carries an OpcodeList1 (per-row or per-column deltas, maps, polynomials) now has it applied on the sample's own 0 to 1 scale. Before, a delta of 0.1 added 6553.5 to a sample, which clipped the picture.
