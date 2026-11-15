package com.theowlops.boom.core.ui.components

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
import com.theowlops.boom.R
import com.theowlops.boom.core.ui.motion.BoomEasing
import com.theowlops.boom.core.ui.motion.BoomMotion
import com.theowlops.boom.core.ui.motion.isReducedMotion
import com.theowlops.boom.core.ui.motion.motionSpec
import com.theowlops.boom.core.ui.theme.BoomWorking

/** Boomi's current status, reflected in how the avatar is presented. */
enum class BoomiStatus {
    IDLE,
    THINKING,
    ERROR,
    SUCCESS,
}

/**
 * Circular avatar of Boomi (the Boom owl mascot) that feels "alive".
 *
 * Status variants (all transitions are animated, never snapping):
 * - [BoomiStatus.IDLE]: plain avatar with a very subtle breathing scale loop.
 * - [BoomiStatus.THINKING]: gentle vertical bounce + a working-color arc ring
 *   rotating around the avatar (desktop parity: the --status-working purple
 *   is a status color, not the accent — see [BoomWorking]).
 * - [BoomiStatus.ERROR]: eases into grayscale over 300ms.
 * - [BoomiStatus.SUCCESS]: accent ring that scales/fades in with a spring.
 */
@Composable
fun BoomiAvatar(
    size: Dp = 40.dp,
    status: BoomiStatus = BoomiStatus.IDLE,
    modifier: Modifier = Modifier,
) {
    val density = LocalDensity.current
    val primary = MaterialTheme.colorScheme.primary
    val reduced = isReducedMotion()

    // ERROR: ease into grayscale instead of cutting to it instantly.
    val targetSaturation = if (status == BoomiStatus.ERROR) 0f else 1f
    val saturation by animateFloatAsState(
        targetValue = targetSaturation,
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.Panel, easing = BoomEasing.Standard),
        ),
        label = "boomi-saturation",
    )
    val colorFilter = ColorFilter.colorMatrix(ColorMatrix().apply { setToSaturation(saturation) })

    // One shared infinite clock drives the "alive" loops; per-status weights
    // fade each effect in/out so switching status never jumps.
    val loop = rememberInfiniteTransition(label = "boomi-loop")

    // IDLE: very subtle breathing (scale 1.0 -> 1.02 over 3s).
    val breathe by loop.animateFloat(
        initialValue = 1f,
        targetValue = 1.02f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 3000),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "boomi-breathe",
    )
    val idleWeight by animateFloatAsState(
        targetValue = if (status == BoomiStatus.IDLE) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.Panel, easing = BoomEasing.Standard),
        ),
        label = "boomi-idle-weight",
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
            animation = tween(durationMillis = 850, easing = BoomEasing.Standard),
            repeatMode = RepeatMode.Reverse,
        ),
        label = "boomi-bounce",
    )
    val ringRotation by loop.animateFloat(
        initialValue = 0f,
        targetValue = 360f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1400),
            repeatMode = RepeatMode.Restart,
        ),
        label = "boomi-ring-rotation",
    )
    val thinkingWeight by animateFloatAsState(
        targetValue = if (status == BoomiStatus.THINKING) 1f else 0f,
        animationSpec = motionSpec(
            tween(durationMillis = BoomMotion.Enter, easing = BoomEasing.Standard),
        ),
        label = "boomi-thinking-weight",
    )

    // SUCCESS: accent ring scales/fades in with the no-bounce panel spring
    // instead of popping.
    val successWeight by animateFloatAsState(
        targetValue = if (status == BoomiStatus.SUCCESS) 1f else 0f,
        animationSpec = motionSpec(BoomEasing.springPanel()),
        label = "boomi-success-weight",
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
                        color = BoomWorking.copy(alpha = thinkingWeight),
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
            painter = painterResource(R.drawable.boomi_mascot),
            contentDescription = "Boomi",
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
