# Inspect compositor surface upload work

In an ordinary active Lawn session, query the existing read-only WindowDebug1
service (without root or a debug input switch):

```sh
busctl --user call org.cutefish.WindowDebug1 /org/cutefish/WindowDebug1 \
  org.cutefish.WindowDebug1 TextureUploadStats
```

The response is a dictionary of five named unsigned 64-bit integers. It
reports **one live compositor hierarchy**, across all heads, capture passes,
and explicit surface uploads. It is not a per-output counter. The method
uses the existing window-diagnostics session admission and is unavailable
while the session is blocked or asleep.

- `indexed_examined`: dirty-index entries examined by batch update passes.
- `copied_storage_transactions_accepted`: guarded copied-storage transactions
  accepted by the uploader, including a compatible no-damage no-op. Imported
  DMA-BUF and already-owned shared texture adoption are excluded.
- `deferral_decisions`: actual decisions to leave a mapped, hidden, unshared
  copied attachment pending, including repeated reconsideration of that debt.
- `coalesced_applied_updates`: applied attachment/clear updates that replaced
  or merged an already-indexed transaction.
- `pending`: number of indexed transactions right now (a gauge).

The first four values are cumulative, saturating counters for the current
hierarchy lifetime. Capture two snapshots around a workload and subtract
those counters only while the same compositor hierarchy is running. Record
`pending` separately at both endpoints; do not add it over intervals. Do not
sum these values for different outputs or treat accepted transactions as GPU
copy calls, transferred bytes, fence completions, or watts. EGL/GLES and
Vulkan can both legitimately accept a zero-damage update without copying,
and a Vulkan upload may remain staged until it is actually sampled. This
method does not estimate physical GPU traffic or battery consumption.

See [paired laptop observation](frame-plan-laptop-observation.md) for matched
session workloads and independent battery-meter measurements.
