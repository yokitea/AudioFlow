package app.audioflow.probe

import android.content.Context

object Probe {
    init {
        System.loadLibrary("afprobe")
    }

    /** mode: 0 = L-only, 1 = R-only, 2 = L 440 / R 880. Results go to logcat tag AFProbe. */
    external fun start(context: Context, mode: Int)
}
