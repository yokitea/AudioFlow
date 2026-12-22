package app.audioflow.aaprobe

object Probe {
    init {
        System.loadLibrary("aaprobe")
    }

    /**
     * rate: 0 = all rates (44.1/48/96/192k); mode: 0 = default, 1 = EXCLUSIVE,
     * 2 = LOW_LATENCY, 3 = EXCLUSIVE+LOW_LATENCY, 9 = all modes.
     * Results go to logcat tag AFProbe.
     */
    external fun start(rate: Int, mode: Int)
}
