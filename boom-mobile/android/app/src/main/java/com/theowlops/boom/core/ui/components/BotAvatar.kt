package com.theowlops.boom.core.ui.components

import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.keyframes
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.geometry.RoundRect
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.clipPath
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.theowlops.boom.core.ui.motion.BoomEasing
import com.theowlops.boom.core.ui.motion.isReducedMotion
import kotlin.math.abs

/**
 * BotAvatar — per-bot avatar, Grok-style (matches the desktop reference
 * design: 12 organic SHAPES + plain oval eyes + a freely chosen body
 * COLOR, drawn with Canvas — no image assets).
 *
 *   FLOWER  6-petal flower   — breathe
 *   BLOB    asymmetric blob  — jelly
 *   HAT     top-heavy blob   — nod
 *   AMOEBA  wavy blob        — wiggle
 *   SQUIRCLE rounded square  — sway
 *   DROP    teardrop         — bob
 *   GEM     faceted diamond  — rock
 *   STAR    rounded 8-star   — puff
 *   CLOUD   cloud puffs      — sway
 *   OVAL    vertical oval    — breathe
 *   WAVE    side-wavy blob   — wiggle
 *   PUFF    wide puff        — jelly
 *
 * Liveliness: eyes blink every ~4s; [BotAvatarStatus.THINKING] rocks
 * the body and darts the eyes side to side. Eye color auto-contrasts
 * against the body color. Shape and color derive from the bot id hash
 * unless explicitly given (`variantName` / `colorHex`).
 */
enum class BotAvatarVariant {
    FLOWER, BLOB, HAT, AMOEBA, SQUIRCLE, DROP, GEM, STAR, CLOUD, OVAL, WAVE, PUFF,
}


/** Motion/state layer on top of the variant idle motion. */
enum class BotAvatarStatus {
    IDLE,
    THINKING,
}

/**
 * Deterministic blob variant for a bot id. djb2, identical to the desktop
 * `botVariant` so the same bot gets the same face everywhere.
 */
/** Body colors the picker offers; also the hash palette. */
val BOT_AVATAR_COLORS = listOf(
    0xFFFFFFFF, 0xFF8B5A2B, 0xFFEF4444, 0xFFF97316, 0xFFEAB308, 0xFF22C55E,
    0xFF14B8A6, 0xFF3B82F6, 0xFFA855F7, 0xFFEC4899, 0xFF6B7280,
)

private fun djb2(botId: String): Int {
    var h = 5381
    for (c in botId) {
        h = (h shl 5) + h + c.code
    }
    return h
}

/**
 * Deterministic avatar shape for a bot id. djb2, identical to the desktop
 * `botVariant` so the same bot gets the same shape everywhere. An explicit
 * `variantName` (backend `avatar_variant`) wins when valid.
 */
fun botAvatarVariant(botId: String, variantName: String? = null): BotAvatarVariant {
    if (!variantName.isNullOrBlank()) {
        val match = BotAvatarVariant.entries.firstOrNull { it.name == variantName.uppercase() }
        if (match != null) return match
    }
    val variants = BotAvatarVariant.entries
    return variants[abs(djb2(botId)) % variants.size]
}

/** Body color: explicit `#rrggbb` wins, else hash into the palette. */
fun botAvatarBodyColor(botId: String, colorHex: String? = null): Color {
    if (!colorHex.isNullOrBlank() && Regex("^#[0-9a-fA-F]{6}$").matches(colorHex)) {
        return Color(colorHex.removePrefix("#").toLong(16) or 0xFF000000)
    }
    return Color(BOT_AVATAR_COLORS[abs(djb2(botId)) % BOT_AVATAR_COLORS.size])
}

/** Eye color with readable contrast against a body color. */
fun eyeColorForBody(body: Color): Color {
    val lum = 0.2126f * body.red + 0.7152f * body.green + 0.0722f * body.blue
    return if (lum > 0.55f) Color(0xFF18181B) else Color(0xFFFAFAFA)
}

@Composable
fun BotAvatar(
    /** Stable bot id — hashed into a deterministic variant. */
    botId: String,
    size: Dp = 40.dp,
    status: BotAvatarStatus = BotAvatarStatus.IDLE,
    /** When false, renders statically (no animation). Defaults to true. */
    animated: Boolean = true,
    /** Backend `avatar_variant` name, when the bot picked one. */
    variantName: String? = null,
    /** Backend `avatar_color` (`#rrggbb`), when the bot picked one. */
    colorHex: String? = null,
    modifier: Modifier = Modifier,
) {
    val variant = botAvatarVariant(botId, variantName)
    val bodyColor = botAvatarBodyColor(botId, colorHex)
    val eyeColor = eyeColorForBody(bodyColor)
    val density = LocalDensity.current
    // Reduced motion: render the avatar statically, like the desktop does.
    // (The infinite transition below still ticks, but none of its values
    // are applied when [effectiveAnimated] is false.)
    val effectiveAnimated = animated && !isReducedMotion()
    val transition = rememberInfiniteTransition(label = "bot-avatar")

    // --- blink: eyes shut briefly every ~4.2s --------------------------------
    val blink by transition.animateFloat(
        initialValue = 1f,
        targetValue = 1f,
        animationSpec = infiniteRepeatable(
            animation = keyframes {
                durationMillis = 4200
                1f at 0
                1f at 3800
                0.08f at 3920
                1f at 4040
            },
            repeatMode = RepeatMode.Restart,
        ),
        label = "blink",
    )

    // --- per-variant idle motions ---------------------------------------------
    val breathe by transition.animateFloat(1f, 1.045f,
        infiniteRepeatable(tween(3200, easing = BoomEasing.Standard), RepeatMode.Reverse), "breathe")
    val rock by transition.animateFloat(-4f, 4f,
        infiniteRepeatable(tween(3800, easing = BoomEasing.Standard), RepeatMode.Reverse), "rock")
    val wiggle by transition.animateFloat(-7f, 7f,
        infiniteRepeatable(tween(1300, easing = BoomEasing.Standard), RepeatMode.Reverse), "wiggle")
    val jellyX by transition.animateFloat(1f, 1.07f,
        infiniteRepeatable(tween(2800, easing = BoomEasing.Standard), RepeatMode.Reverse), "jellyX")
    val jellyY by transition.animateFloat(1f, 0.93f,
        infiniteRepeatable(tween(2800, easing = BoomEasing.Standard), RepeatMode.Reverse), "jellyY")
    val bob by transition.animateFloat(0f, 1f,
        infiniteRepeatable(tween(3000, easing = BoomEasing.Standard), RepeatMode.Reverse), "bob")
    val sway by transition.animateFloat(-1f, 1f,
        infiniteRepeatable(tween(3400, easing = BoomEasing.Standard), RepeatMode.Reverse), "sway")
    val puff by transition.animateFloat(1f, 1.08f,
        infiniteRepeatable(tween(4200, easing = BoomEasing.Standard), RepeatMode.Reverse), "puff")
    val nodRot by transition.animateFloat(-6f, 6f,
        infiniteRepeatable(tween(3000, easing = BoomEasing.Standard), RepeatMode.Reverse), "nodRot")
    val nodDip by transition.animateFloat(0f, 1f,
        infiniteRepeatable(tween(3000, easing = BoomEasing.Standard), RepeatMode.Reverse), "nodDip")
    // Thinking: eyes dart side to side.
    val dart by transition.animateFloat(-1f, 1f,
        infiniteRepeatable(tween(650, easing = BoomEasing.Standard), RepeatMode.Reverse), "dart")
    // Idle: slow eye drift — the avatar looks around on its own.
    val drift by transition.animateFloat(-1f, 1f,
        infiniteRepeatable(tween(4600, easing = BoomEasing.Standard), RepeatMode.Reverse), "drift")

    // Resolve one transform from variant + status.
    var scaleX = 1f
    var scaleY = 1f
    var rotation = 0f
    var transXDp = 0f
    var transYDp = 0f
    if (effectiveAnimated) {
        if (status == BotAvatarStatus.THINKING) {
            rotation = rock
        } else {
            when (variant) {
                BotAvatarVariant.FLOWER -> { scaleX = breathe; scaleY = breathe }
                BotAvatarVariant.BLOB -> { scaleX = jellyX; scaleY = jellyY }
                BotAvatarVariant.HAT -> { rotation = nodRot; transYDp = 2f * nodDip }
                BotAvatarVariant.AMOEBA -> rotation = wiggle
                BotAvatarVariant.SQUIRCLE -> transXDp = 2.5f * sway
                BotAvatarVariant.DROP -> transYDp = -3f * bob
                BotAvatarVariant.GEM -> rotation = rock
                BotAvatarVariant.STAR -> { scaleX = puff; scaleY = puff }
                BotAvatarVariant.CLOUD -> transXDp = 2.5f * sway
                BotAvatarVariant.OVAL -> { scaleX = breathe; scaleY = breathe }
                BotAvatarVariant.WAVE -> rotation = wiggle
                BotAvatarVariant.PUFF -> { scaleX = jellyX; scaleY = jellyY }
            }
        }
    }
    val eyeDartDp = if (effectiveAnimated && status == BotAvatarStatus.THINKING) 4f * dart else 0f
    val eyeDriftDp = if (effectiveAnimated && status == BotAvatarStatus.IDLE) 1.5f * drift else 0f
    val eyeBlink = if (effectiveAnimated) blink else 1f

    // Dp → px factors, computed once outside the draw scope.
    val transXPx = with(density) { transXDp.dp.toPx() }
    val transYPx = with(density) { transYDp.dp.toPx() }
    val eyeDartPx = with(density) { eyeDartDp.dp.toPx() } + with(density) { eyeDriftDp.dp.toPx() }
    // Canvas diameter in px (the Dp parameter shadows DrawScope.size
    // inside the Canvas block, so this must be computed out here).
    val diameterPx = with(density) { size.toPx() }

    Box(
        modifier = modifier
            .size(size)
            .shadow(elevation = 4.dp, shape = CircleShape, clip = false)
            .graphicsLayer {
                this.scaleX = scaleX
                this.scaleY = scaleY
                this.rotationZ = rotation
                this.translationX = transXPx
                this.translationY = transYPx
            }
            .semantics { contentDescription = "Bot avatar" },
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val r = diameterPx / 2f
            val c = center

            // Soft glow while thinking.
            if (status == BotAvatarStatus.THINKING) {
                drawCircle(
                    color = eyeColor.copy(alpha = 0.18f),
                    radius = r * 1.12f,
                    center = c,
                )
            }

            // Unit: viewBox 64 -> r/32 px per unit; v = (x, y) in viewBox coords.
            val u = r / 32f
            fun px(x: Float) = c.x + (x - 32f) * u
            fun py(y: Float) = c.y + (y - 32f) * u
            fun Path.addBodyOval(cx: Float, cy: Float, rx: Float, ry: Float) =
                addOval(
                    Rect(
                        offset = Offset(px(cx) - rx * u, py(cy) - ry * u),
                        size = Size(rx * 2f * u, ry * 2f * u),
                    ),
                )
            fun Path.addBodyRoundRect(x: Float, y: Float, w: Float, h: Float, rad: Float) =
                addRoundRect(
                    RoundRect(
                        rect = Rect(
                            offset = Offset(px(x), py(y)),
                            size = Size(w * u, h * u),
                        ),
                        cornerRadius = CornerRadius(rad * u),
                    ),
                )

            // Body silhouette as ONE path (fill + gloss clip share it),
            // mirroring the desktop SHAPES.
            val shape = Path()
            when (variant) {
                BotAvatarVariant.FLOWER -> with(shape) {
                    val petals = listOf(32f to 19.5f, 42.8f to 25.8f, 42.8f to 38.2f,
                        32f to 44.5f, 21.2f to 38.2f, 21.2f to 25.8f)
                    for ((x, y) in petals) addBodyOval(x, y, 10.5f, 10.5f)
                    addBodyOval(32f, 32f, 12.5f, 12.5f)
                }
                BotAvatarVariant.BLOB -> with(shape) {
                    addBodyOval(32f, 34f, 19f, 17f)
                    addBodyOval(20f, 24f, 9f, 9f)
                    addBodyOval(44f, 25f, 8f, 8f)
                }
                BotAvatarVariant.HAT -> with(shape) {
                    addBodyRoundRect(15f, 9f, 34f, 24f, 11f)
                    addBodyOval(32f, 43f, 17f, 13f)
                }
                BotAvatarVariant.AMOEBA -> with(shape) {
                    addBodyOval(24f, 28f, 13f, 13f)
                    addBodyOval(38f, 25f, 11f, 11f)
                    addBodyOval(31f, 42f, 12f, 12f)
                    addBodyOval(43f, 40f, 9f, 9f)
                    addBodyOval(19f, 41f, 8f, 8f)
                }
                BotAvatarVariant.SQUIRCLE -> shape.addBodyRoundRect(10f, 10f, 44f, 44f, 15f)
                BotAvatarVariant.DROP -> with(shape) {
                    moveTo(px(32f), py(5f))
                    cubicTo(px(40f), py(16f), px(52f), py(30f), px(52f), py(41f))
                    cubicTo(px(52f), py(52f), px(43f), py(59f), px(32f), py(59f))
                    cubicTo(px(21f), py(59f), px(12f), py(52f), px(12f), py(41f))
                    cubicTo(px(12f), py(30f), px(24f), py(16f), px(32f), py(5f))
                    close()
                }
                BotAvatarVariant.GEM -> with(shape) {
                    moveTo(px(32f), py(10f))
                    lineTo(px(47f), py(24f))
                    lineTo(px(40f), py(52f))
                    lineTo(px(24f), py(52f))
                    lineTo(px(17f), py(24f))
                    close()
                }
                BotAvatarVariant.STAR -> with(shape) {
                    moveTo(px(32f), py(9f))
                    lineTo(px(38f), py(21f)); lineTo(px(51f), py(15f))
                    lineTo(px(45f), py(27.5f)); lineTo(px(58f), py(32f))
                    lineTo(px(45f), py(36.5f)); lineTo(px(51f), py(49f))
                    lineTo(px(38f), py(43f)); lineTo(px(32f), py(55f))
                    lineTo(px(26f), py(43f)); lineTo(px(13f), py(49f))
                    lineTo(px(19f), py(36.5f)); lineTo(px(6f), py(32f))
                    lineTo(px(19f), py(27.5f)); lineTo(px(13f), py(15f))
                    lineTo(px(26f), py(21f)); close()
                }
                BotAvatarVariant.CLOUD -> with(shape) {
                    addBodyOval(22f, 37f, 10f, 10f)
                    addBodyOval(34f, 28f, 13f, 13f)
                    addBodyOval(46f, 37f, 9f, 9f)
                    addBodyRoundRect(13f, 34f, 40f, 13f, 6f)
                }
                BotAvatarVariant.OVAL -> shape.addBodyOval(32f, 32f, 16f, 23f)
                BotAvatarVariant.WAVE -> with(shape) {
                    addBodyOval(32f, 34f, 20f, 16f)
                    addBodyOval(14f, 29f, 7f, 7f)
                    addBodyOval(50f, 39f, 7f, 7f)
                }
                BotAvatarVariant.PUFF -> with(shape) {
                    addBodyOval(32f, 37f, 23f, 15f)
                    addBodyOval(20f, 27f, 8f, 8f)
                    addBodyOval(32f, 23f, 9f, 9f)
                    addBodyOval(44f, 27f, 8f, 8f)
                }
            }

            // 3D paint: radial gradient (light top-left -> base -> darker
            // rim), like the desktop avatar.
            fun shadeOf(col: Color, amt: Float): Color = if (amt >= 0f) Color(
                red = col.red + (1f - col.red) * amt,
                green = col.green + (1f - col.green) * amt,
                blue = col.blue + (1f - col.blue) * amt,
                alpha = 1f,
            ) else Color(
                red = col.red * (1f + amt),
                green = col.green * (1f + amt),
                blue = col.blue * (1f + amt),
                alpha = 1f,
            )
            drawPath(
                path = shape,
                brush = Brush.radialGradient(
                    colors = listOf(shadeOf(bodyColor, 0.42f), bodyColor, shadeOf(bodyColor, -0.22f)),
                    center = Offset(px(24f), py(20f)),
                    radius = r * 1.5f,
                ),
            )
            // Gloss highlight + bottom shade, clipped to the silhouette.
            clipPath(shape) {
                withTransform({ rotate(-18f, Offset(px(23f), py(17f))) }) {
                    drawOval(
                        color = Color.White.copy(alpha = 0.34f),
                        topLeft = Offset(px(23f) - 15f * u, py(17f) - 9f * u),
                        size = Size(30f * u, 18f * u),
                    )
                }
                drawOval(
                    color = Color.Black.copy(alpha = 0.13f),
                    topLeft = Offset(px(32f) - 21f * u, py(55f) - 11f * u),
                    size = Size(42f * u, 22f * u),
                )
            }

            // Plain oval eyes (64 viewBox -> u-scaled), blink + dart. Eye
            // placement mirrors the desktop SHAPES eye configs.
            val eyes = when (variant) {
                BotAvatarVariant.FLOWER -> floatArrayOf(26.5f, 37.5f, 32f, 4f, 6.5f)
                BotAvatarVariant.BLOB -> floatArrayOf(26f, 38f, 33f, 4.2f, 6.8f)
                BotAvatarVariant.HAT -> floatArrayOf(26f, 38f, 38f, 4f, 6.5f)
                BotAvatarVariant.AMOEBA -> floatArrayOf(27f, 39f, 32f, 4f, 6.5f)
                BotAvatarVariant.SQUIRCLE -> floatArrayOf(25.5f, 38.5f, 32f, 4.2f, 6.8f)
                BotAvatarVariant.DROP -> floatArrayOf(26f, 38f, 42f, 4f, 6.2f)
                BotAvatarVariant.GEM -> floatArrayOf(26f, 38f, 34f, 4f, 6.5f)
                BotAvatarVariant.STAR -> floatArrayOf(26f, 38f, 33f, 4f, 6f)
                BotAvatarVariant.CLOUD -> floatArrayOf(27f, 39f, 37f, 4f, 6.2f)
                BotAvatarVariant.OVAL -> floatArrayOf(25.5f, 38.5f, 32f, 4f, 6.8f)
                BotAvatarVariant.WAVE -> floatArrayOf(26f, 38f, 33f, 4.2f, 6.8f)
                BotAvatarVariant.PUFF -> floatArrayOf(26f, 38f, 35f, 4f, 6.2f)
            }
            for (i in 0..1) {
                val o = Offset(px(eyes[i * 4]) + eyeDartPx, py(eyes[i * 4 + 2]))
                withTransform({ scale(scaleX = 1f, scaleY = eyeBlink, pivot = o) }) {
                    drawOval(
                        color = eyeColor,
                        topLeft = o - Offset(eyes[i * 4 + 3] * u, eyes[i * 4 + 4] * u),
                        size = Size(eyes[i * 4 + 3] * 2f * u, eyes[i * 4 + 4] * 2f * u),
                    )
                    // Glossy catch-light dot — sells the 3D, alive feel.
                    drawCircle(
                        color = Color.White.copy(alpha = 0.9f),
                        radius = maxOf(1.1f, eyes[i * 4 + 3] * 0.3f * u),
                        center = o + Offset(-eyes[i * 4 + 3] * 0.32f * u, -eyes[i * 4 + 4] * 0.34f * u),
                    )
                }
            }
        }
    }
}
