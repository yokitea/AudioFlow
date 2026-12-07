package app.audioflow.probe

import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import app.audioflow.probe.ui.main.MainScreen

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        val mode = intent.getIntExtra("mode", -1)
        if (mode in 0..2) {
            Probe.start(this, mode)
        }
        setContent { MainScreen() }
    }
}
