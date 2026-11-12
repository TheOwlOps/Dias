package com.theowlops.boom.core.ui.components

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.foundation.background
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.Card
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.unit.dp

/**
 * Fade + trượt nhẹ lên 16dp khi [visible] = true.
 *
 * @param visible true để hiện với animation, false để ẩn.
 * @param delayMillis delay trước khi animation bắt đầu (dùng cho stagger).
 * @param content nội dung bên trong.
 */
@Composable
fun FadeIn(
    visible: Boolean,
    modifier: Modifier = Modifier,
    delayMillis: Int = 0,
    content: @Composable () -> Unit
) {
    val slideOffsetPx = with(LocalDensity.current) { 16.dp.roundToPx() }
    val enterSpec = tween<Float>(
        durationMillis = 250,
        delayMillis = delayMillis,
        easing = FastOutSlowInEasing
    )
    AnimatedVisibility(
        visible = visible,
        modifier = modifier,
        enter = fadeIn(animationSpec = enterSpec) +
            slideInVertically(
                animationSpec = tween(
                    durationMillis = 250,
                    delayMillis = delayMillis,
                    easing = FastOutSlowInEasing
                ),
                initialOffsetY = { slideOffsetPx }
            ),
        exit = fadeOut(animationSpec = tween(durationMillis = 200))
    ) {
        content()
    }
}

/**
 * Column mà các children xuất hiện stagger: mỗi child delay thêm
 * [staggerDelayMillis] so với child trước đó.
 *
 * @param items danh sách lambda composable, mỗi item tự bọc trong [FadeIn].
 */
@Composable
fun StaggeredColumn(
    items: List<@Composable () -> Unit>,
    modifier: Modifier = Modifier,
    verticalArrangement: Arrangement.Vertical = Arrangement.Top,
    horizontalAlignment: Alignment.Horizontal = Alignment.Start,
    staggerDelayMillis: Int = 60
) {
    Column(
        modifier = modifier,
        verticalArrangement = verticalArrangement,
        horizontalAlignment = horizontalAlignment
    ) {
        items.forEachIndexed { index, item ->
            FadeIn(
                visible = true,
                delayMillis = index * staggerDelayMillis
            ) {
                item()
            }
        }
    }
}

/**
 * Placeholder loading dạng shimmer: gradient xám chạy ngang vô hạn, chu kỳ 1200ms.
 * Dùng khi nội dung đang tải.
 */
@Composable
fun ShimmerBox(
    modifier: Modifier = Modifier
) {
    val transition = rememberInfiniteTransition(label = "shimmer")
    val progress by transition.animateFloat(
        initialValue = 0f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = tween(durationMillis = 1200, easing = LinearEasing),
            repeatMode = RepeatMode.Restart
        ),
        label = "shimmerProgress"
    )
    val base = MaterialTheme.colorScheme.surfaceVariant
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

/**
 * Card có animation thu nhỏ còn 0.97 khi nhấn, giữ ripple mặc định của Material3.
 */
@Composable
fun PressableCard(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    content: @Composable ColumnScope.() -> Unit
) {
    val interactionSource = remember { MutableInteractionSource() }
    val pressed by interactionSource.collectIsPressedAsState()
    val scale by animateFloatAsState(
        targetValue = if (pressed) 0.97f else 1f,
        animationSpec = spring(
            dampingRatio = Spring.DampingRatioMediumBouncy,
            stiffness = Spring.StiffnessMedium
        ),
        label = "pressScale"
    )
    Card(
        onClick = onClick,
        enabled = enabled,
        interactionSource = interactionSource,
        modifier = modifier.graphicsLayer(
            scaleX = scale,
            scaleY = scale
        ),
        content = content
    )
}
