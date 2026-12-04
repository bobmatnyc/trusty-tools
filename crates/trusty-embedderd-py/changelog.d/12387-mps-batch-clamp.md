Fixed
- The Python sidecar clamps its MPS encode batch to 128 (was 512), so one encode stays under the supervisor's 4096 MB footprint ceiling. Measured peak footprint at 512 texts x 256 tokens: 8126 MB at batch 512, 2431 MB at 128, with no throughput loss (#12387).
