package com.phoneconnect.ui.media

import android.graphics.BitmapFactory
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.VolumeOff
import androidx.compose.material.icons.automirrored.filled.VolumeUp
import androidx.compose.material.icons.filled.MusicNote
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material.icons.filled.Refresh
import androidx.compose.material.icons.filled.SkipNext
import androidx.compose.material.icons.filled.SkipPrevious
import androidx.compose.material.icons.filled.Stop
import androidx.compose.material3.Card
import androidx.compose.material3.FilledIconButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.dp
import com.phoneconnect.proto.v1.MediaActionType
import com.phoneconnect.proto.v1.MediaStateUpdate
import com.phoneconnect.proto.v1.PlaybackStatus
import com.phoneconnect.proto.v1.VolumeUpdate

@Composable
fun MediaScreen(
    padding: PaddingValues,
    mediaState: MediaStateUpdate,
    volumeState: VolumeUpdate,
    onRefresh: () -> Unit,
    onAction: (String, MediaActionType) -> Unit,
    onSeek: (String, Long) -> Unit,
    onVolumeSet: (Float?, Boolean?) -> Unit,
) {
    var selectedPlayerId by remember(mediaState.activePlayerId) {
        mutableStateOf(mediaState.activePlayerId)
    }

    val players = mediaState.playersList
    val currentPlayer = players.firstOrNull { it.playerId == selectedPlayerId }
        ?: players.firstOrNull()

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(padding)
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(14.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.SpaceBetween,
        ) {
            Text("Trình phát trên PC", style = MaterialTheme.typography.titleMedium)
            IconButton(onClick = onRefresh) {
                Icon(Icons.Default.Refresh, contentDescription = "Làm mới")
            }
        }

        if (players.isNotEmpty()) {
            LazyRow(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                items(players, key = { it.playerId }) { player ->
                    FilterChip(
                        selected = player.playerId == currentPlayer?.playerId,
                        onClick = { selectedPlayerId = player.playerId },
                        label = { Text(player.playerName.ifBlank { player.playerId }) },
                    )
                }
            }
        }

        Card(modifier = Modifier.fillMaxWidth()) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(16.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                val artBytes = currentPlayer?.albumArt?.toByteArray()
                val artBitmap = remember(currentPlayer?.albumArtHash) {
                    if (artBytes != null && artBytes.isNotEmpty()) {
                        BitmapFactory.decodeByteArray(artBytes, 0, artBytes.size)
                    } else null
                }

                if (artBitmap != null) {
                    Image(
                        bitmap = artBitmap.asImageBitmap(),
                        contentDescription = "Album Art",
                        contentScale = ContentScale.Crop,
                        modifier = Modifier
                            .size(160.dp)
                            .clip(RoundedCornerShape(12.dp)),
                    )
                } else {
                    Icon(
                        Icons.Default.MusicNote,
                        contentDescription = null,
                        modifier = Modifier.size(96.dp),
                        tint = MaterialTheme.colorScheme.primary,
                    )
                }

                Spacer(Modifier.height(12.dp))
                Text(
                    currentPlayer?.title?.ifBlank { "Không có nội dung đang phát" }
                        ?: "Không có trình phát nào hoạt động",
                    style = MaterialTheme.typography.titleMedium,
                )
                if (!currentPlayer?.artist.isNullOrBlank()) {
                    Text(
                        currentPlayer!!.artist,
                        style = MaterialTheme.typography.bodyMedium,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                }

                if (currentPlayer != null && currentPlayer.durationMs > 0) {
                    Spacer(Modifier.height(10.dp))
                    val dur = currentPlayer.durationMs.toFloat().coerceAtLeast(1f)
                    val remotePos = currentPlayer.positionMs.toFloat().coerceIn(0f, dur)
                    var isSeeking by remember(currentPlayer.playerId) { mutableStateOf(false) }
                    var seekDraft by remember(currentPlayer.playerId) { mutableFloatStateOf(remotePos) }
                    val displayPos = if (isSeeking) seekDraft.coerceIn(0f, dur) else remotePos

                    Slider(
                        value = displayPos,
                        onValueChange = { newPos ->
                            if (currentPlayer.canSeek) {
                                isSeeking = true
                                seekDraft = newPos
                            }
                        },
                        onValueChangeFinished = {
                            if (currentPlayer.canSeek) {
                                onSeek(currentPlayer.playerId, seekDraft.toLong())
                            }
                            isSeeking = false
                        },
                        valueRange = 0f..dur,
                        enabled = currentPlayer.canSeek,
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Text(formatMs(displayPos.toLong()), style = MaterialTheme.typography.labelSmall)
                        Text(formatMs(currentPlayer.durationMs), style = MaterialTheme.typography.labelSmall)
                    }
                }

                Spacer(Modifier.height(12.dp))
                val targetId = currentPlayer?.playerId.orEmpty()
                val isPlaying = currentPlayer?.status == PlaybackStatus.PLAYBACK_STATUS_PLAYING
                Row(
                    horizontalArrangement = Arrangement.spacedBy(12.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    IconButton(onClick = { onAction(targetId, MediaActionType.MEDIA_ACTION_PREVIOUS) }) {
                        Icon(Icons.Default.SkipPrevious, contentDescription = "Trước")
                    }
                    FilledIconButton(
                        modifier = Modifier.size(56.dp),
                        onClick = { onAction(targetId, MediaActionType.MEDIA_ACTION_PLAY_PAUSE) },
                    ) {
                        Icon(
                            if (isPlaying) Icons.Default.Pause else Icons.Default.PlayArrow,
                            contentDescription = "Phát/Tạm dừng",
                        )
                    }
                    IconButton(onClick = { onAction(targetId, MediaActionType.MEDIA_ACTION_NEXT) }) {
                        Icon(Icons.Default.SkipNext, contentDescription = "Tiếp")
                    }
                    IconButton(onClick = { onAction(targetId, MediaActionType.MEDIA_ACTION_STOP) }) {
                        Icon(Icons.Default.Stop, contentDescription = "Dừng")
                    }
                }
            }
        }

        // System Volume card
        Card(modifier = Modifier.fillMaxWidth()) {
            val remoteVol = volumeState.level.coerceIn(0f, 1f)
            var isDraggingVol by remember { mutableStateOf(false) }
            var volDraft by remember { mutableFloatStateOf(remoteVol) }
            val displayVol = if (isDraggingVol) volDraft.coerceIn(0f, 1f) else remoteVol

            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(14.dp),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                IconButton(onClick = { onVolumeSet(null, !volumeState.muted) }) {
                    Icon(
                        if (volumeState.muted) Icons.AutoMirrored.Filled.VolumeOff
                        else Icons.AutoMirrored.Filled.VolumeUp,
                        contentDescription = "Tắt/Bật tiếng",
                    )
                }
                Slider(
                    value = displayVol,
                    onValueChange = {
                        isDraggingVol = true
                        volDraft = it
                        onVolumeSet(it, null)
                    },
                    onValueChangeFinished = {
                        isDraggingVol = false
                    },
                    modifier = Modifier.weight(1f),
                )
                Text("${(displayVol * 100).toInt()}%", style = MaterialTheme.typography.bodySmall)
            }
        }
    }
}

private fun formatMs(ms: Long): String {
    val totalSec = ms / 1000
    val m = totalSec / 60
    val s = totalSec % 60
    return "%d:%02d".format(m, s)
}
