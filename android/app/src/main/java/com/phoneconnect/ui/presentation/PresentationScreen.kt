package com.phoneconnect.ui.presentation

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.automirrored.filled.ArrowForward
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.DarkMode
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Button
import androidx.compose.material3.Card
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import com.phoneconnect.proto.v1.PresentationCommand

@Composable
fun PresentationScreen(
    padding: PaddingValues,
    volumeKeysEnabled: Boolean,
    onVolumeKeysToggle: (Boolean) -> Unit,
    onCommand: (PresentationCommand) -> Unit,
) {
    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(padding)
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Card(modifier = Modifier.fillMaxWidth()) {
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(16.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.SpaceBetween,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text("Dùng nút cứng Âm lượng", style = MaterialTheme.typography.titleSmall)
                    Text(
                        "Tăng âm lượng = Slide tiếp · Giảm âm lượng = Slide trước",
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
                Switch(
                    checked = volumeKeysEnabled,
                    onCheckedChange = onVolumeKeysToggle,
                )
            }
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f),
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            OutlinedButton(
                modifier = Modifier
                    .weight(1f)
                    .fillMaxSize(),
                onClick = { onCommand(PresentationCommand.PRESENTATION_COMMAND_PREV) },
            ) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = null)
                    Spacer(Modifier.height(6.dp))
                    Text("Slide trước")
                }
            }

            Button(
                modifier = Modifier
                    .weight(1.4f)
                    .fillMaxSize(),
                onClick = { onCommand(PresentationCommand.PRESENTATION_COMMAND_NEXT) },
            ) {
                Column(horizontalAlignment = Alignment.CenterHorizontally) {
                    Icon(Icons.AutoMirrored.Filled.ArrowForward, contentDescription = null)
                    Spacer(Modifier.height(6.dp))
                    Text("Slide tiếp")
                }
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            OutlinedButton(
                modifier = Modifier.weight(1f),
                onClick = { onCommand(PresentationCommand.PRESENTATION_COMMAND_START) },
            ) {
                Icon(Icons.Default.PlayArrow, contentDescription = null)
                Spacer(Modifier.padding(2.dp))
                Text("Bắt đầu (F5)")
            }
            OutlinedButton(
                modifier = Modifier.weight(1f),
                onClick = { onCommand(PresentationCommand.PRESENTATION_COMMAND_START_CURRENT) },
            ) {
                Text("Từ slide này")
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            OutlinedButton(
                modifier = Modifier.weight(1f),
                onClick = { onCommand(PresentationCommand.PRESENTATION_COMMAND_BLACK_SCREEN) },
            ) {
                Icon(Icons.Default.DarkMode, contentDescription = null)
                Spacer(Modifier.padding(2.dp))
                Text("Màn hình đen (B)")
            }
            OutlinedButton(
                modifier = Modifier.weight(1f),
                onClick = { onCommand(PresentationCommand.PRESENTATION_COMMAND_EXIT) },
            ) {
                Icon(Icons.Default.Close, contentDescription = null)
                Spacer(Modifier.padding(2.dp))
                Text("Thoát (Esc)")
            }
        }
    }
}
