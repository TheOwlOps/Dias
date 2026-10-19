package com.theowlops.boom.core.ui.components

import androidx.compose.animation.core.FastOutSlowInEasing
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
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.drawscope.withTransform
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import kotlin.math.abs

/**
 * BotAvatar — per-bot blob avatar, Grok-style. Matches the desktop
 * `BotAvatar.tsx` design: a soft blob with two tilted oval eyes, drawn with
 * Canvas — no image assets.
 *
 * Each bot is deterministically assigned one of 8 variants (body color +
 * expressive face + signature idle motion) from a djb2 hash of its id —
 * the same hash the desktop uses, so a bot looks the same on desktop and
 * mobile. Faces follow xAI's Grokbot philosophy: consistent construction,
 * expressive eyes, one distinguishing accessory each:
 *
 *   GHOST  white blob        curious round eyes + sprout    — breathe
 *   INK    black blob        sleepy lidded eyes + antenna   — rock
 *   SLATE  gray blob         happy closed eyes + blush      — wiggle
 *   PEACH  pastel peach      sparkle eyes + tiny bow        — jelly
 *   MINT   pastel mint       classic oval eyes + leaf       — bob
 *   SKY    pastel blue       round eyes + glasses           — sway
 *   LAV    pastel purple     wink + star                    — puff
 *   LEMON  pastel yellow     wide oval eyes + tuft          — nod
 *
 * Liveliness (like Grokbot): eyes blink every ~4s; [BotAvatarStatus.THINKING]
 * makes the body rock and the eyes dart side to side.
 *
 * This is the *bot* avatar. The brand mascot (owl image) is [BoomiAvatar],
 * used on the setup welcome screen.
 */
enum class BotAvatarVariant(
    /** Body color. */
    val body: Color,
    /** Eye color. */
    val eye: Color,
) {
    GHOST(Color(0xFFF4F4F5), Color(0xFF18181B)),
    INK(Color(0xFF26262B), Color(0xFFFAFAFA)),
    SLATE(Color(0xFFA1A1AA), Color(0xFF27272A)),
    PEACH(Color(0xFFFFD9C4), Color(0xFF432818)),
    MINT(Color(0xFFC8EED9), Color(0xFF14342A)),
    SKY(Color(0xFFCDE7FF), Color(0xFF1D3557)),
    LAV(Color(0xFFE2D3FB), Color(0xFF3B2A5E)),
    LEMON(Color(0xFFFFEDBE), Color(0xFF57430F)),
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
fun botAvatarVariant(botId: String): BotAvatarVariant {
    var h = 5381
    for (c in botId) {
        h = (h shl 5) + h + c.code
    }
    val variants = BotAvatarVariant.entries
    return variants[abs(h) % variants.size]
}

@Composable
fun BotAvatar(
    /** Stable bot id — hashed into a deterministic variant. */
    botId: String,
    size: Dp = 40.dp,
    status: BotAvatarStatus = BotAvatarStatus.IDLE,
    /** When false, renders statically (no animation). Defaults to true. */
    animated: Boolean = true,
    modifier: Modifier = Modifier,
) {
    val variant = botAvatarVariant(botId)
    val density = LocalDensity.current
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
        infiniteRepeatable(tween(3200, easing = FastOutSlowInEasing), RepeatMode.Reverse), "breathe")
    val rock by transition.animateFloat(-4f, 4f,
        infiniteRepeatable(tween(3800, easing = FastOutSlowInEasing), RepeatMode.Reverse), "rock")
    val wiggle by transition.animateFloat(-7f, 7f,
        infiniteRepeatable(tween(1300, easing = FastOutSlowInEasing), RepeatMode.Reverse), "wiggle")
    val jellyX by transition.animateFloat(1f, 1.07f,
        infiniteRepeatable(tween(2800, easing = FastOutSlowInEasing), RepeatMode.Reverse), "jellyX")
    val jellyY by transition.animateFloat(1f, 0.93f,
        infiniteRepeatable(tween(2800, easing = FastOutSlowInEasing), RepeatMode.Reverse), "jellyY")
    val bob by transition.animateFloat(0f, 1f,
        infiniteRepeatable(tween(3000, easing = FastOutSlowInEasing), RepeatMode.Reverse), "bob")
    val sway by transition.animateFloat(-1f, 1f,
        infiniteRepeatable(tween(3400, easing = FastOutSlowInEasing), RepeatMode.Reverse), "sway")
    val puff by transition.animateFloat(1f, 1.08f,
        infiniteRepeatable(tween(4200, easing = FastOutSlowInEasing), RepeatMode.Reverse), "puff")
    val nodRot by transition.animateFloat(-6f, 6f,
        infiniteRepeatable(tween(3000, easing = FastOutSlowInEasing), RepeatMode.Reverse), "nodRot")
    val nodDip by transition.animateFloat(0f, 1f,
        infiniteRepeatable(tween(3000, easing = FastOutSlowInEasing), RepeatMode.Reverse), "nodDip")
    // Thinking: eyes dart side to side.
    val dart by transition.animateFloat(-1f, 1f,
        infiniteRepeatable(tween(650, easing = FastOutSlowInEasing), RepeatMode.Reverse), "dart")

    // Resolve one transform from variant + status.
    var scaleX = 1f
    var scaleY = 1f
    var rotation = 0f
    var transXDp = 0f
    var transYDp = 0f
    if (animated) {
        if (status == BotAvatarStatus.THINKING) {
            rotation = rock
        } else {
            when (variant) {
                BotAvatarVariant.GHOST -> { scaleX = breathe; scaleY = breathe }
                BotAvatarVariant.INK -> rotation = rock
                BotAvatarVariant.SLATE -> rotation = wiggle
                BotAvatarVariant.PEACH -> { scaleX = jellyX; scaleY = jellyY }
                BotAvatarVariant.MINT -> transYDp = -3f * bob
                BotAvatarVariant.SKY -> transXDp = 2.5f * sway
                BotAvatarVariant.LAV -> { scaleX = puff; scaleY = puff }
                BotAvatarVariant.LEMON -> { rotation = nodRot; transYDp = 2f * nodDip }
            }
        }
    }
    val eyeDartDp = if (animated && status == BotAvatarStatus.THINKING) 4f * dart else 0f
    val eyeBlink = if (animated) blink else 1f

    // Dp → px factors, computed once outside the draw scope.
    val transXPx = with(density) { transXDp.dp.toPx() }
    val transYPx = with(density) { transYDp.dp.toPx() }
    val eyeDartPx = with(density) { eyeDartDp.dp.toPx() }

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
            val r = size.minDimension / 2f
            val c = center

            // Soft glow while thinking.
            if (status == BotAvatarStatus.THINKING) {
                drawCircle(
                    color = variant.eye.copy(alpha = 0.18f),
                    radius = r * 1.12f,
                    center = c,
                )
            }

            // Blob body.
            drawCircle(color = variant.body, radius = r, center = c)

            // Faces mirror the desktop VariantFace (64 viewBox → unit = r/32):
            // expressive eyes + one accessory per variant (Grokbot style).
            val eye = variant.eye
            val body = variant.body
            // Happy-closed-eye ∪ arc, centered on (cx, cy), half-width hw.
            fun happyArc(cx: Float, cy: Float, hw: Float) {
                val path = Path().apply {
                    moveTo(c + Offset(cx - hw, cy))
                    quadraticTo(
                        c.x + cx, c.y + cy + hw * 0.94f,
                        c.x + cx + hw, c.y + cy,
                    )
                }
                withTransform({ scale(sx = 1f, sy = eyeBlink, pivot = c + Offset(cx, cy)) }) {
                    drawPath(
                        path = path,
                        color = eye,
                        style = Stroke(width = r * 0.11f, cap = StrokeCap.Round),
                    )
                }
            }
            // Four-point sparkle centered on (cx, cy) with radius s.
            fun sparkle(cx: Float, cy: Float, s: Float) {
                val o = c + Offset(cx, cy)
                val path = Path().apply {
                    moveTo(o.x, o.y - s)
                    cubicTo(o.x + s * 0.14f, o.y - s * 0.28f, o.x + s * 0.28f, o.y - s * 0.14f, o.x + s, o.y)
                    cubicTo(o.x + s * 0.28f, o.y + s * 0.14f, o.x + s * 0.14f, o.y + s * 0.28f, o.x, o.y + s)
                    cubicTo(o.x - s * 0.14f, o.y + s * 0.28f, o.x - s * 0.28f, o.y + s * 0.14f, o.x - s, o.y)
                    cubicTo(o.x - s * 0.28f, o.y - s * 0.14f, o.x - s * 0.14f, o.y - s * 0.28f, o.x, o.y - s)
                    close()
                }
                withTransform({ scale(sx = 1f, sy = eyeBlink, pivot = o) }) {
                    drawPath(path = path, color = eye)
                }
            }
            fun ovalEye(cx: Float, cy: Float, rx: Float, ry: Float, tilt: Float) {
                val o = c + Offset(cx + eyeDartPx, cy)
                withTransform({
                    rotate(degrees = tilt, pivot = o)
                    scale(sx = 1f, sy = eyeBlink, pivot = o)
                }) {
                    drawOval(
                        color = eye,
                        topLeft = o - Offset(rx, ry),
                        size = Size(rx * 2f, ry * 2f),
                    )
                }
            }
            fun roundEye(cx: Float, cy: Float, rad: Float) {
                val o = c + Offset(cx + eyeDartPx, cy)
                withTransform({ scale(sx = 1f, sy = eyeBlink, pivot = o) }) {
                    drawCircle(color = eye, radius = rad, center = o)
                }
            }

            when (variant) {
                BotAvatarVariant.GHOST -> {
                    // Sprout.
                    drawLine(eye, c + Offset(0f, -0.75f * r), c + Offset(0f, -0.94f * r),
                        strokeWidth = r * 0.08f, cap = StrokeCap.Round)
                    withTransform({ rotate(-28f, c + Offset(-0.14f * r, -0.89f * r)) }) {
                        drawOval(eye, c + Offset(-0.14f * r, -0.89f * r) - Offset(0.11f * r, 0.07f * r),
                            Size(0.22f * r, 0.14f * r))
                    }
                    withTransform({ rotate(28f, c + Offset(0.14f * r, -0.89f * r)) }) {
                        drawOval(eye, c + Offset(0.14f * r, -0.89f * r) - Offset(0.11f * r, 0.07f * r),
                            Size(0.22f * r, 0.14f * r))
                    }
                    // Curious round eyes.
                    roundEye(-0.25f * r, -0.125f * r, 0.22f * r)
                    roundEye(0.25f * r, -0.125f * r, 0.22f * r)
                }
                BotAvatarVariant.INK -> {
                    // Antenna.
                    drawLine(eye, c + Offset(0.34f * r, -0.72f * r), c + Offset(0.53f * r, -0.91f * r),
                        strokeWidth = r * 0.08f, cap = StrokeCap.Round)
                    drawCircle(eye, r * 0.08f, c + Offset(0.53f * r, -0.91f * r))
                    // Sleepy lidded ovals.
                    ovalEye(-0.25f * r, -0.125f * r, 0.19f * r, 0.25f * r, 0f)
                    ovalEye(0.25f * r, -0.125f * r, 0.19f * r, 0.25f * r, 0f)
                    // Lids in body color.
                    drawLine(body, c + Offset(-0.45f * r + eyeDartPx, -0.23f * r), c + Offset(-0.05f * r + eyeDartPx, -0.23f * r),
                        strokeWidth = r * 0.10f, cap = StrokeCap.Round)
                    drawLine(body, c + Offset(0.05f * r + eyeDartPx, -0.23f * r), c + Offset(0.45f * r + eyeDartPx, -0.23f * r),
                        strokeWidth = r * 0.10f, cap = StrokeCap.Round)
                }
                BotAvatarVariant.SLATE -> {
                    // Blush.
                    drawOval(eye.copy(alpha = 0.28f),
                        c + Offset(-0.56f * r, 0.09f * r) - Offset(0.13f * r, 0.08f * r),
                        Size(0.26f * r, 0.16f * r))
                    drawOval(eye.copy(alpha = 0.28f),
                        c + Offset(0.56f * r, 0.09f * r) - Offset(0.13f * r, 0.08f * r),
                        Size(0.26f * r, 0.16f * r))
                    // Happy closed eyes.
                    happyArc(-0.25f * r + eyeDartPx, -0.125f * r, 0.22f * r)
                    happyArc(0.25f * r + eyeDartPx, -0.125f * r, 0.22f * r)
                }
                BotAvatarVariant.PEACH -> {
                    // Bow.
                    val knot = c + Offset(0.53f * r, -0.72f * r)
                    drawPath(Path().apply {
                        moveTo(knot.x, knot.y); lineTo(knot.x - 0.19f * r, knot.y - 0.08f * r)
                        lineTo(knot.x - 0.19f * r, knot.y + 0.08f * r); close()
                    }, eye)
                    drawPath(Path().apply {
                        moveTo(knot.x, knot.y); lineTo(knot.x + 0.19f * r, knot.y - 0.08f * r)
                        lineTo(knot.x + 0.19f * r, knot.y + 0.08f * r); close()
                    }, eye)
                    drawCircle(eye, r * 0.07f, knot)
                    // Sparkle eyes.
                    sparkle(-0.25f * r + eyeDartPx, -0.125f * r, 0.22f * r)
                    sparkle(0.25f * r + eyeDartPx, -0.125f * r, 0.22f * r)
                }
                BotAvatarVariant.MINT -> {
                    // Leaf.
                    drawLine(eye, c + Offset(0f, -0.78f * r), c + Offset(0f, -0.92f * r),
                        strokeWidth = r * 0.07f, cap = StrokeCap.Round)
                    withTransform({ rotate(24f, c + Offset(0.11f * r, -0.89f * r)) }) {
                        drawOval(eye, c + Offset(0.11f * r, -0.89f * r) - Offset(0.10f * r, 0.06f * r),
                            Size(0.20f * r, 0.12f * r))
                    }
                    // Classic tilted ovals.
                    ovalEye(-0.25f * r, -0.16f * r, 0.20f * r, 0.30f * r, -8f)
                    ovalEye(0.28f * r, -0.19f * r, 0.20f * r, 0.30f * r, 8f)
                }
                BotAvatarVariant.SKY -> {
                    // Glasses ride with the eyes (same dart offset).
                    val gl = c + Offset(eyeDartPx, 0f)
                    drawCircle(eye, r * 0.27f, gl + Offset(-0.31f * r, -0.125f * r),
                        style = Stroke(width = r * 0.08f))
                    drawCircle(eye, r * 0.27f, gl + Offset(0.31f * r, -0.125f * r),
                        style = Stroke(width = r * 0.08f))
                    drawLine(eye, gl + Offset(-0.05f * r, -0.16f * r), gl + Offset(0.05f * r, -0.16f * r),
                        strokeWidth = r * 0.08f, cap = StrokeCap.Round)
                    roundEye(-0.31f * r, -0.125f * r, 0.17f * r)
                    roundEye(0.31f * r, -0.125f * r, 0.17f * r)
                }
                BotAvatarVariant.LAV -> {
                    // Star.
                    sparkle(0f, -0.81f * r, 0.14f * r)
                    // Wink: round left, happy right.
                    roundEye(-0.25f * r, -0.125f * r, 0.22f * r)
                    happyArc(0.28f * r + eyeDartPx, -0.125f * r, 0.22f * r)
                }
                BotAvatarVariant.LEMON -> {
                    // Tuft.
                    val base = c + Offset(0f, -0.80f * r)
                    drawLine(eye, base, c + Offset(-0.11f * r, -0.95f * r),
                        strokeWidth = r * 0.075f, cap = StrokeCap.Round)
                    drawLine(eye, base, c + Offset(0f, -0.97f * r),
                        strokeWidth = r * 0.075f, cap = StrokeCap.Round)
                    drawLine(eye, base, c + Offset(0.11f * r, -0.95f * r),
                        strokeWidth = r * 0.075f, cap = StrokeCap.Round)
                    // Wide curious ovals.
                    ovalEye(-0.25f * r, -0.16f * r, 0.22f * r, 0.31f * r, -11f)
                    ovalEye(0.25f * r, -0.16f * r, 0.22f * r, 0.31f * r, 11f)
                }
            }
        }
    }
}
