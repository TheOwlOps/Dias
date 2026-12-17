package com.theowlops.dias.core.ui.components

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.ColorFilter
import androidx.compose.ui.graphics.ColorMatrix
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.rotate
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.theowlops.dias.R
import com.theowlops.dias.core.ui.motion.DiasEasing
import com.theowlops.dias.core.ui.motion.DiasMotion
import com.theowlops.dias.core.ui.motion.isReducedMotion
import com.theowlops.dias.core.ui.motion.motionSpec
import com.theowlops.dias.core.ui.theme.DiasWorking

/** Diasi's current status, reflected in how the avatar is presented. */
enum class DiasiStatus {
    IDLE,
    THINKING,
    ERROR,
    SUCCESS,
}

/**
 * Circular avatar of Diasi (the Dias owl mascot) that feels "alive".
 *
 * Status variants (all transitions are animated, never snapping):
 * - [DiasiStatus.IDLE]: plain avatar with a very subtle breathing scale loop.
 * - [DiasiStatus.THINKING]: gentle vertical bounce + a working-color arc ring
 *   rotating around the avatar (desktop parity: the --status-working purple
 *   is a status color, not the accent — see [DiasWorking]).
 * - [DiasiStatus.ERROR]: eases into grayscale over 300ms.
 * - [DiasiStatus.SUCCESS]: accent ring that scales/fades in with a spring.
 */
@Composable
fun DiasiAvatar(
    size: Dp = 40.dp,
    status: DiasiStatus = DiasiStatus.IDLE,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val primary = MaterialTheme.colorScheme.primary
    val reduced = isReducedMotion()

    // ERROR: ease into grayscale instead of cutting to it instantly.
    val targetSaturation = if (status == DiasiStatus.ERROR) 0f else 1f
    val saturation by animateFloatAsState(
        targetValue = targetSaturation,
        animationSpec = motionSpec(
            tween(durationMillis = DiasMotion.Panel, easing = DiasEasing.Standard),
        ),
        label = "diasi-saturation",
    )
    val colorFilter = ColorFilter.colorMatrix(ColorMatrix().apply { setToSaturation(saturation) })

    // One shared infinite clock drives the "alive" loops; per-status weights
    // fade each effect in/out so switching status never jumps.
    val loop = rememberInfiniteTransition(label = "diasi-loop")

    // IDLE: very subtle breathing (scale 1.0 -> 1.02 over 3s).
    val breathe by loop.animateFloat(
        initialValue = 1f,
        targetValue = 1.02f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 3000),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "diasi-breathe",
    )
    val idleWeight by animateFloatAsState(
        targetValue = if (status == DiasiStatus.IDLE) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = DiasMotion.Panel, easing = DiasEasing.Standard),
        ),
        label = "diasi-idle-weight",
    )
    // Reduced motion: the loops below still tick but are never applied.
    val breatheScale = if (reduced) 1f else 1f + (breathe - 1f) * idleWeight

    // THINKING: gentle vertical bounce (4dp) + rotating working-color ring.
    // (Was a spring() inside infiniteRepeatable — a SpringSpec is not a
    // DurationBasedAnimationSpec, so this never compiled; a tween with
    // the shared easing gives the same soft back-and-forth.)
    val bounceDistancePx = with(density) { 4.dp.toPx() }
    val bounce by loop.animateFloat(
        initialValue = 0f,
        targetValue = -bounceDistancePx,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 850, easing = DiasEasing.Standard),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "diasi-bounce",
    )
    val ringRotation by loop.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1400),
            repeatMode = RepeatMode.Restart,
        ),
        label = "diasi-ring-rotation",
    )
    val thinkingWeight by animateFloatAsState(
        targetValue = if (status == DiasiStatus.THINKING) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = DiasMotion.Enter, easing = DiasEasing.Standard),
        ),
        label = "diasi-thinking-weight",
    )

    // SUCCESS: accent ring scales/fades in with the no-bounce panel spring
    // instead of popping.
    val successWeight by animateFloatAsState(
        targetValue = if (status == DiasiStatus.SUCCESS) 1f else 0f,
        animationSpec = motionSpec(DiasEasing.springPanel()),
        label = "diasi-success-weight",
    )

    Box(
        modifier = modifier.size(size),
        contentAlignment = Alignment.Center,
    ) {
        // Status rings are drawn behind the avatar.
        Canvas(modifier = Modifier.fillMaxSize()) {
            val diameterPx = size.toPx()
            val ringWidth = 2.5.dp.toPx()
            // Rings sit just outside the circular avatar.
            val ringDiameter = diameterPx + 3.5.dp.toPx() * 2 - ringWidth
            val ringTopLeft = Offset(
                x = (diameterPx - ringDiameter) / 2,
                y = (diameterPx - ringDiameter) / 2,
            )
            val ringSize = Size(ringDiameter, ringDiameter)

            // THINKING: working-color arc sweeping around the avatar.
            if (thinkingWeight > 0.01f) {
                rotate(if (reduced) 0f else ringRotation) {
                    drawArc(
                        color = DiasWorking.copy(alpha = thinkingWeight),
                        startAngle = -90f,
                        sweepAngle = 110f,
                        useCenter = false,
                        topLeft = ringTopLeft,
                        size = ringSize,
                        style = Stroke(width = ringWidth, cap = StrokeCap.Round),
                    )
                }
            }
            // SUCCESS: accent ring that scales + fades in.
            if (successWeight > 0.01f) {
                val scaledDiameter = ringDiameter * (0.92f + 0.08f * successWeight)
                val scaledTopLeft = Offset(
                    x = (diameterPx - scaledDiameter) / 2,
                    y = (diameterPx - scaledDiameter) / 2,
                )
                drawArc(
                    color = primary.copy(alpha = successWeight),
                    startAngle = 0f,
                    sweepAngle = 360f,
                    useCenter = false,
                    topLeft = scaledTopLeft,
                    size = Size(scaledDiameter, scaledDiameter),
                    style = Stroke(width = 2.dp.toPx(), cap = StrokeCap.Round),
                )
            }
        }

        Image(
            painter = painterResource(R.drawable.diasi_mascot),
            contentDescription = "Diasi",
            modifier = Modifier
                .fillMaxSize()
                .graphicsLayer {
                    scaleX = breatheScale
                    scaleY = breatheScale
                    translationY = if (reduced) 0f else bounce * thinkingWeight
                }
                .clip(CircleShape),
            colorFilter = colorFilter,
        )
    }
}
