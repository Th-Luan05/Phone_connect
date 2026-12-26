package com.phoneconnect.ui.touchpad

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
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
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.input.pointer.positionChange
import androidx.compose.ui.unit.dp
import com.phoneconnect.proto.v1.MouseButton
import com.phoneconnect.proto.v1.MouseButtonAction
import kotlin.math.abs

@Composable
fun TouchpadScreen(
    padding: PaddingValues,
    initialSensitivity: Float,
    onSensitivityChange: (Float) -> Unit,
    onMove: (Float, Float) -> Unit,
    onButton: (MouseButton, MouseButtonAction) -> Unit,
    onScroll: (Float, Float) -> Unit,
) {
    var sensitivity by remember { mutableFloatStateOf(initialSensitivity) }
    var dragLock by remember { mutableStateOf(false) }

    Column(
        modifier = Modifier
            .fillMaxSize()
            .padding(padding)
            .padding(16.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp),
    ) {
        Row(
            modifier = Modifier.fillMaxWidth(),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text("Độ nhạy: ${"%.1f".format(sensitivity)}x", style = MaterialTheme.typography.bodySmall)
            Slider(
                value = sensitivity,
                onValueChange = {
                    sensitivity = it
                    onSensitivityChange(it)
                },
                valueRange = 0.4f..4.0f,
                modifier = Modifier.weight(1f),
            )
            OutlinedButton(
                onClick = {
                    dragLock = !dragLock
                    onButton(
                        MouseButton.MOUSE_BUTTON_LEFT,
                        if (dragLock) MouseButtonAction.MOUSE_BUTTON_ACTION_DOWN
                        else MouseButtonAction.MOUSE_BUTTON_ACTION_UP,
                    )
                },
                colors = if (dragLock) {
                    ButtonDefaults.outlinedButtonColors(
                        containerColor = MaterialTheme.colorScheme.primaryContainer
                    )
                } else {
                    ButtonDefaults.outlinedButtonColors()
                },
            ) {
                Text(if (dragLock) "Đang giữ-kéo" else "Giữ-kéo")
            }
        }

        // Multi-touch trackpad surface
        Box(
            modifier = Modifier
                .fillMaxWidth()
                .weight(1f)
                .clip(RoundedCornerShape(16.dp))
                .background(MaterialTheme.colorScheme.surfaceVariant)
                .border(1.dp, MaterialTheme.colorScheme.outline, RoundedCornerShape(16.dp))
                .pointerInput(sensitivity) {
                    awaitEachGesture {
                        val firstDown = awaitFirstDown(requireUnconsumed = false)
                        val downTime = firstDown.uptimeMillis
                        var maxPointers = 1
                        var totalDistance = 0f
                        var scrollAccumX = 0f
                        var scrollAccumY = 0f

                        while (true) {
                            val event = awaitPointerEvent()
                            val active = event.changes.filter { it.pressed }
                            if (active.size > maxPointers) {
                                maxPointers = active.size
                            }

                            if (active.isEmpty()) {
                                val elapsed = event.changes.firstOrNull()?.uptimeMillis?.minus(downTime) ?: 0L
                                if (totalDistance < 14f && elapsed < 260L) {
                                    when (maxPointers) {
                                        1 -> onButton(MouseButton.MOUSE_BUTTON_LEFT, MouseButtonAction.MOUSE_BUTTON_ACTION_CLICK)
                                        2 -> onButton(MouseButton.MOUSE_BUTTON_RIGHT, MouseButtonAction.MOUSE_BUTTON_ACTION_CLICK)
                                        3 -> onButton(MouseButton.MOUSE_BUTTON_MIDDLE, MouseButtonAction.MOUSE_BUTTON_ACTION_CLICK)
                                    }
                                }
                                break
                            }

                            if (active.size == 1 && maxPointers == 1) {
                                val delta = active[0].positionChange()
                                totalDistance += abs(delta.x) + abs(delta.y)
                                if (abs(delta.x) > 0.2f || abs(delta.y) > 0.2f) {
                                    onMove(delta.x * sensitivity, delta.y * sensitivity)
                                    active[0].consume()
                                }
                            } else if (active.size >= 2) {
                                val avgDx = active.map { it.positionChange().x }.average().toFloat()
                                val avgDy = active.map { it.positionChange().y }.average().toFloat()
                                totalDistance += abs(avgDx) + abs(avgDy)
                                scrollAccumX += avgDx
                                scrollAccumY += avgDy
                                val step = 28f
                                val sx = (scrollAccumX / step).toInt()
                                val sy = (scrollAccumY / step).toInt()
                                if (sx != 0 || sy != 0) {
                                    scrollAccumX -= sx * step
                                    scrollAccumY -= sy * step
                                    onScroll(sx.toFloat(), sy.toFloat())
                                }
                                active.forEach { it.consume() }
                            }
                        }
                    }
                },
            contentAlignment = Alignment.Center,
        ) {
            Column(horizontalAlignment = Alignment.CenterHorizontally) {
                Text("Vùng Touchpad", style = MaterialTheme.typography.titleMedium)
                Spacer(Modifier.height(4.dp))
                Text(
                    "1 ngón: Di chuột / Chạm trái · 2 ngón: Cuộn / Chạm phải · 3 ngón: Giữa",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }

        Row(
            modifier = Modifier.fillMaxWidth(),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Button(
                modifier = Modifier.weight(1f),
                onClick = { onButton(MouseButton.MOUSE_BUTTON_LEFT, MouseButtonAction.MOUSE_BUTTON_ACTION_CLICK) },
            ) {
                Text("Click Trái")
            }
            OutlinedButton(
                onClick = { onButton(MouseButton.MOUSE_BUTTON_MIDDLE, MouseButtonAction.MOUSE_BUTTON_ACTION_CLICK) },
            ) {
                Text("Giữa")
            }
            Button(
                modifier = Modifier.weight(1f),
                onClick = { onButton(MouseButton.MOUSE_BUTTON_RIGHT, MouseButtonAction.MOUSE_BUTTON_ACTION_CLICK) },
            ) {
                Text("Click Phải")
            }
        }
    }
}
