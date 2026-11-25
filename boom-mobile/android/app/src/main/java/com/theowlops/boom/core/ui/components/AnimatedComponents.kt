package com.theowlops.boom.core.ui.components

import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.unit.dp
import com.theowlops.boom.core.ui.motion.BoomMotion
import com.theowlops.boom.core.ui.motion.isReducedMotion

/**
 * Placeholder loading dạng shimmer: gradient xám chạy ngang vô hạn, chu kỳ
 * [BoomMotion.Shimmer] ms. Dùng khi nội dung đang tải — thay cho spinner
 * trần. Under reduced motion the sweep stops and the box renders as a
 * static placeholder.
 */
@Composable
fun ShimmerBox(
    modifier: Modifier = Modifier
) {
    val base = MaterialTheme.colorScheme.surfaceVariant
    if (isReducedMotion()) {
        Box(
            modifier = modifier
                .clip(RoundedCornerShape(8.dp))
                .background(base.copy(alpha = 0.5f))
        )
        return
    }
    val transition = rememberInfiniteTransition(label = "shimmer")
    val progress by transition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = BoomMotion.Shimmer, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "shimmerProgress"
    )
    val shimmerColors = listOf(
        base.copy(alpha = 0.5f),
        base,
        base.copy(alpha = 0.5f)
    )
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(8.dp))
            .background(
                Brush.linearGradient(
                    colors = shimmerColors,
                    start = Offset(x = progress * 900f - 300f, y = 0f),
                    end = Offset(x = progress * 900f, y = 0f)
                )
            )
    )
}
