### Print more than fits in memory
- A print or contact sheet too large for memory can now keep its rendered photos on disk: the dialog that says so offers **Use the Disk**. It is slower and needs free space while it runs.
- It helps jobs with many photos at 8 bits. It is not offered for 16-bit output, and Rotate to Fit leaves it little to save in a PDF.
- Scripts and agents: pass `spill: true` when the refusal offers `useDisk`.
