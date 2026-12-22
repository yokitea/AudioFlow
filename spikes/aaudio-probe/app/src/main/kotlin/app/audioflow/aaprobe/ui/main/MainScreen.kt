package app.audioflow.aaprobe.ui.main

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
import app.audioflow.aaprobe.Probe

@Composable
fun MainScreen() {
    val context = LocalContext.current
    MaterialTheme {
        Column(
            modifier = Modifier.fillMaxSize().padding(24.dp),
            verticalArrangement = Arrangement.spacedBy(16.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Text("AAudio bit-perfect probe", style = MaterialTheme.typography.headlineSmall)
            Text("logcat: adb logcat -s AFProbe")
            Button(onClick = { Probe.start(0, 9) }) { Text("Run full matrix") }
        }
    }
}
