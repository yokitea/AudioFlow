package app.audioflow.aaprobe

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import app.audioflow.aaprobe.ui.main.MainScreen

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val rate = intent.getIntExtra("rate", 0)
        val mode = intent.getIntExtra("mode", 9)
        Probe.start(rate, mode)
        setContent { MainScreen() }
    }
}
