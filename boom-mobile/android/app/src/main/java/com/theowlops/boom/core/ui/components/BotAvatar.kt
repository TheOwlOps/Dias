package com.theowlops.boom.core.ui.components

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.size
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.withFrameMillis
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.vector.PathParser
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.theowlops.boom.core.ui.motion.isReducedMotion
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.cos
import kotlin.math.floor
import kotlin.math.pow
import kotlin.math.sin
import kotlinx.coroutines.delay

/**
 * BotAvatar — dàn nhân vật Rogue (30 con: 24 daruma + Thạch Sao,
 * Bé Cụt, Thạch Jelly, Nấm Lùn, Bánh Bao), cùng dàn với desktop/PWA.
 * Dữ liệu vẽ sinh từ engine gốc ở [ROGUE_CHARACTERS]; chuyển động
 * port từ sampleMotion của Rogue (15 motion, tất định theo thời gian).
 *
 * Danh tính khớp desktop `botCharacter`: variant là id nhân vật
 * ("daruma-do") thì mặc nguyên; variant cũ "<shape>.<face>..." hoặc
 * không có thì hash djb2 ra một con cố định.
 */

enum class BotAvatarStatus {
    IDLE,
    THINKING,
}

private fun djb2(seed: String): Int {
    var h = 5381
    for (c in seed) h = (h shl 5) + h + c.code
    return abs(h)
}

/** Con nhân vật của bot, khớp desktop/PWA. */
internal fun botCharacter(botId: String, variantName: String? = null): RogueCharacterArt {
    if (variantName != null) ROGUE_CHARACTER_BY_ID[variantName]?.let { return it }
    val seed = if (!variantName.isNullOrEmpty()) "variant:$variantName" else botId
    return ROGUE_CHARACTERS[djb2(seed) % ROGUE_CHARACTERS.size]
}

/* --- chuyển động (port sampleMotion của Rogue) ---------------------- */

private data class MotionTransform(
    val x: Float = 0f,
    val y: Float = 0f,
    val rotation: Float = 0f,
    val scaleX: Float = 1f,
    val scaleY: Float = 1f,
)

private fun sinF(v: Double): Float = sin(v).toFloat()
private fun hump(p: Double): Double = sin(p * PI).pow(1.4)
private fun easeInOut(u: Double): Double = if (u < 0.5) 2 * u * u else 1 - (-2 * u + 2).pow(2) / 2

private fun sampleMotion(motion: String, t: Double): MotionTransform {
    val base = MotionTransform()
    return when (motion) {
        "bob" -> {
            val lift = hump((t * 1.4) % 1)
            base.copy(
                y = (-lift * 34).toFloat(),
                scaleY = (1 + (lift - 0.5) * 0.05).toFloat(),
                scaleX = (1 - (lift - 0.5) * 0.04).toFloat(),
            )
        }
        "sway" -> base.copy(
            rotation = sinF(t * 1.8) * 6f,
            x = sinF(t * 1.8) * 14f,
            y = abs(sinF(t * 1.8)) * -6f,
        )
        "wave" -> base.copy(rotation = sinF(t * 3.2) * 9f, y = sinF(t * 1.6) * 6f)
        "dance" -> {
            val beat = t * 2.2
            val lift = abs(sin(beat * PI))
            MotionTransform(
                x = sinF(beat * PI) * 22f,
                y = (-lift * 40).toFloat(),
                rotation = sinF(beat * PI) * 10f,
                scaleX = (1 + (0.5 - lift) * 0.07).toFloat(),
                scaleY = (1 + (lift - 0.5) * 0.09).toFloat(),
            )
        }
        "jump" -> {
            val p = (t * 0.9) % 1
            when {
                p < 0.18 -> {
                    val u = easeInOut(p / 0.18)
                    base.copy(y = (u * 16).toFloat(), scaleY = (1 - u * 0.14).toFloat(), scaleX = (1 + u * 0.1).toFloat())
                }
                p < 0.62 -> {
                    val u = (p - 0.18) / 0.44
                    val lift = sin(u * PI)
                    base.copy(
                        y = (16 - lift * 166).toFloat(),
                        scaleY = (0.9 + lift * 0.18).toFloat(),
                        scaleX = (1.06 - lift * 0.12).toFloat(),
                        rotation = sinF(u * 2 * PI) * 4f,
                    )
                }
                else -> {
                    val u = easeInOut((p - 0.62) / 0.38)
                    val squash = sin(u * PI)
                    base.copy(
                        y = (squash * 14).toFloat(),
                        scaleY = (1 - squash * 0.13).toFloat(),
                        scaleX = (1 + squash * 0.09).toFloat(),
                    )
                }
            }
        }
        "spin" -> {
            val p = (t * 0.55) % 1
            val turn = if (p < 0.7) easeInOut(p / 0.7) else 1.0
            base.copy(rotation = (turn * 360).toFloat(), y = (-hump(minOf(p / 0.7, 1.0)) * 26).toFloat())
        }
        "squash" -> {
            val s = sin(t * 2.6)
            base.copy(scaleY = (1 + s * 0.1).toFloat(), scaleX = (1 - s * 0.08).toFloat(), y = (-s * 10).toFloat())
        }
        "sleep" -> {
            val b = sin(t * 0.9)
            base.copy(rotation = (3 + b * 2.5).toFloat(), y = (b * 5).toFloat(), scaleY = (1 + b * 0.015).toFloat())
        }
        "celebrate" -> {
            val lift = hump((t * 1.7) % 1)
            MotionTransform(
                x = sinF(t * 5.4) * 10f,
                y = (-lift * 92).toFloat(),
                rotation = sinF(t * 3.4) * 13f,
                scaleX = (1 - (lift - 0.5) * 0.06).toFloat(),
                scaleY = (1 + (lift - 0.5) * 0.08).toFloat(),
            )
        }
        "think" -> base.copy(
            rotation = (-5 + sin(t * 1.1) * 3).toFloat(),
            y = sinF(t * 2.2) * 4f,
            x = sinF(t * 0.55) * 8f,
        )
        "love" -> {
            val beat = abs(sin(t * 2.6)).pow(3)
            val s = (1 + beat * 0.07).toFloat()
            base.copy(scaleX = s, scaleY = s, y = (-beat * 14).toFloat(), rotation = sinF(t * 1.3) * 4f)
        }
        "dizzy" -> MotionTransform(
            x = sinF(t * 2.1) * 26f,
            y = sinF(t * 4.2) * 8f,
            rotation = sinF(t * 2.1) * 16f,
            scaleY = (1 + sin(t * 4.2) * 0.02).toFloat(),
        )
        "peek" -> {
            val p = (t * 0.5) % 1
            val lean = when {
                p < 0.3 -> easeInOut(p / 0.3)
                p < 0.7 -> 1.0
                else -> 1 - easeInOut((p - 0.7) / 0.3)
            }
            val dir = if (floor(t * 0.5).toInt() % 2 == 0) 1 else -1
            base.copy(
                x = (lean * 64 * dir).toFloat(),
                rotation = (lean * 11 * dir).toFloat(),
                y = (lean * 10).toFloat(),
            )
        }
        "march" -> {
            val step = t * 3.4
            MotionTransform(
                x = sinF(step) * 10f,
                y = (-abs(sin(step)) * 22).toFloat(),
                rotation = sinF(step) * 7f,
                scaleY = (1 + abs(cos(step)) * 0.03).toFloat(),
            )
        }
        else -> { // idle
            val b = sin(t * 1.6)
            base.copy(y = (b * 7).toFloat(), scaleY = (1 + b * 0.012).toFloat(), scaleX = (1 - b * 0.008).toFloat())
        }
    }
}

/** Chớp mắt tất định, khớp blinkAt của Rogue. */
private fun blinkAt(t: Double, seed: Int): Double {
    val period = 3.7
    val p = ((t + seed * 1.37) % period) / period
    if (p > 0.045) return 0.0
    return sin((p / 0.045) * PI)
}

/* --- vẽ shape -------------------------------------------------------- */

private data class ParsedShape(
    val kind: Char,
    val path: Path?,
    val cx: Float,
    val cy: Float,
    val rx: Float,
    val ry: Float,
    val corner: Float,
    val fill: Color?,
    val stroke: Color?,
    val strokeWidth: Float,
    val opacity: Float,
    val transforms: List<Pair<String, List<Float>>>,
    val isEye: Boolean,
)

private fun parseColor(hex: String): Color? {
    if (hex == "none" || !hex.startsWith("#")) return null
    val v = hex.removePrefix("#").toLongOrNull(16) ?: return null
    return Color(v or 0xFF000000)
}

private fun parseShapes(art: RogueCharacterArt): List<ParsedShape> =
    art.shapes.map { line ->
        val p = line.split("|")
        val kind = p[0][0]
        val nums = if (kind == 'P') emptyList() else p[1].split(",").map { it.toFloat() }
        ParsedShape(
            kind = kind,
            path = if (kind == 'P') PathParser().parsePathString(p[1]).toPath() else null,
            cx = nums.getOrElse(0) { 0f },
            cy = nums.getOrElse(1) { 0f },
            rx = nums.getOrElse(2) { 0f },
            ry = nums.getOrElse(3) { 0f },
            corner = nums.getOrElse(4) { 0f },
            fill = parseColor(p[2]),
            stroke = parseColor(p[3]),
            strokeWidth = p[4].toFloat(),
            opacity = p[5].toFloat(),
            transforms = if (p[6].isEmpty()) emptyList() else p[6].split(";").map { op ->
                val kv = op.split(":")
                kv[0] to kv[1].split(",").map { it.toFloat() }
            },
            isEye = p[7] == "1",
        )
    }

@Composable
fun BotAvatar(
    /** Stable bot id — hashed into a deterministic character. */
    botId: String,
    size: Dp = 40.dp,
    status: BotAvatarStatus = BotAvatarStatus.IDLE,
    /** When false, renders statically (no animation). Defaults to true. */
    animated: Boolean = true,
    /** Backend `avatar_variant`: character id or legacy look. */
    variantName: String? = null,
    /** Backend `avatar_color` — kept for call-site compatibility;
     *  characters wear their own colours. */
    colorHex: String? = null,
    modifier: Modifier = Modifier,
) {
    val character = remember(botId, variantName) { botCharacter(botId, variantName) }
    val shapes = remember(character.id) { parseShapes(character) }
    val effectiveAnimated = animated && !isReducedMotion()
    val offset = remember(botId) { (djb2(botId) % 100) / 23.0 }

    // Thinking draws motions from its pool like desktop; idle rests.
    var motion by remember { mutableStateOf("idle") }
    LaunchedEffect(status, effectiveAnimated) {
        if (!effectiveAnimated || status != BotAvatarStatus.THINKING) {
            motion = "idle"
            return@LaunchedEffect
        }
        val pool = listOf("think", "sway", "peek", "think")
        var last: String? = null
        while (true) {
            var next = pool.random()
            while (next == last) next = pool.random()
            last = next
            motion = next
            delay(3400 + (0..900).random().toLong())
        }
    }

    var timeSec by remember { mutableFloatStateOf(0.9f) }
    LaunchedEffect(effectiveAnimated) {
        if (!effectiveAnimated) {
            timeSec = 0.9f
            return@LaunchedEffect
        }
        var start = -1L
        while (true) {
            withFrameMillis { frame ->
                if (start < 0) start = frame
                timeSec = (frame - start) / 1000f
            }
        }
    }

    Box(
        modifier = modifier
            .size(size)
            .semantics { contentDescription = character.name },
    ) {
        Canvas(Modifier.size(size)) {
            val k = this.size.minDimension / 1024f
            val t = timeSec + offset
            val m = sampleMotion(motion, t)
            val blink = blinkAt(t, djb2(botId) % 7)
            val eyeScale = maxOf(0.08, 1 - blink).toFloat()
            // Bóng đất: thu nhỏ/mờ dần khi nhân vật nhấc lên.
            val lift = (-m.y / 160f).coerceIn(0f, 1f)
            drawOval(
                color = Color.Black.copy(alpha = 0.16f * (1 - lift * 0.55f)),
                topLeft = Offset((512 - 240 * (1 - lift * 0.35f)) * k, 884 * k),
                size = Size(480 * (1 - lift * 0.35f) * k, 54 * k),
            )
            withTransform({
                translate(m.x * k, m.y * k)
                rotate(m.rotation, Offset(512 * k, 560 * k))
                translate(512 * k, 880 * k)
                scale(m.scaleX, m.scaleY, Offset.Zero)
                translate(-512 * k, -880 * k)
                scale(k, k, Offset.Zero)
            }) {
                for (shape in shapes) {
                    withTransform({
                        for ((op, v) in shape.transforms) {
                            when (op) {
                                "rotate" -> rotate(v[0], Offset(v.getOrElse(1) { 0f }, v.getOrElse(2) { 0f }))
                                "translate" -> translate(v[0], v.getOrElse(1) { 0f })
                                "scale" -> scale(v[0], v.getOrElse(1) { v[0] }, Offset.Zero)
                            }
                        }
                        if (shape.isEye && eyeScale < 1f) {
                            translate(0f, 512f * (1 - eyeScale))
                            scale(1f, eyeScale, Offset.Zero)
                        }
                    }) {
                        val fill = shape.fill?.copy(alpha = shape.opacity)
                        val stroke = shape.stroke?.copy(alpha = shape.opacity)
                        when (shape.kind) {
                            'P' -> shape.path?.let { path ->
                                if (fill != null) drawPath(path, fill)
                                if (stroke != null) {
                                    drawPath(path, stroke, style = Stroke(shape.strokeWidth, cap = StrokeCap.Round))
                                }
                            }
                            'C' -> {
                                val topLeft = Offset(shape.cx - shape.rx, shape.cy - shape.ry)
                                val ovalSize = Size(shape.rx * 2, shape.ry * 2)
                                if (fill != null) drawOval(fill, topLeft, ovalSize)
                                if (stroke != null) drawOval(stroke, topLeft, ovalSize, style = Stroke(shape.strokeWidth))
                            }
                            'R' -> {
                                val topLeft = Offset(shape.cx, shape.cy)
                                val rectSize = Size(shape.rx, shape.ry)
                                val corner = CornerRadius(shape.corner, shape.corner)
                                if (fill != null) drawRoundRect(fill, topLeft, rectSize, corner)
                                if (stroke != null) {
                                    drawRoundRect(stroke, topLeft, rectSize, corner, style = Stroke(shape.strokeWidth))
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
