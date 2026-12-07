package app.audioflow.probe.ui.main

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.dp
import app.audioflow.probe.Probe

@Composable
fun MainScreen() {
    val context = LocalContext.current
    MaterialTheme {
        Column(
            modifier = Modifier.fillMaxSize().padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text("AAudio stereo probe", style = MaterialTheme.typography.headlineSmall)
            Text("logcat: adb logcat -s AFProbe")
            Button(onClick = { Probe.start(context, 0) }) { Text("L only (440 Hz)") }
            Button(onClick = { Probe.start(context, 1) }) { Text("R only (440 Hz)") }
            Button(onClick = { Probe.start(context, 2) }) { Text("L 440 / R 880") }
        }
    }
}
