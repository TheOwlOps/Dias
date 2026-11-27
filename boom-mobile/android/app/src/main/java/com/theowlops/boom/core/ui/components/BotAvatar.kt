package com.theowlops.boom.core.ui.components

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.RepeatMode
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.remember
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
import kotlin.random.Random
import kotlinx.coroutines.delay

/**
 * BotAvatar — per-bot avatar (matches the desktop reference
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
 * Liveliness: eyes blink on a randomized 2.2–6.5s schedule (phase
 * offset per bot id, occasional double blink) and glance aside every
 * ~9–17s; [BotAvatarStatus.THINKING] rocks the body and darts the eyes
 * side to side. Eye color auto-contrasts against the body color.
 * Shape and color derive from the bot id hash unless explicitly given
 * (`variantName` / `colorHex`).
 *
 * The backend `avatar_variant` is a dotted string
 * "<shape>.<face>.<accessory>" using the DESKTOP catalogue names;
 * [parseBotAvatarLook] maps those names onto the native shape / face /
 * accessory enums below (desktop shapes and legacy names fold onto the
 * nearest native silhouette — see the mapping tables in the parser).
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
 * Facial expression, parsed from the second segment of the dotted
 * backend variant. The desktop catalogue has 30 faces; they fold onto
 * these 10 buckets (see [BOT_AVATAR_FACE_MAP]). Faces that only differ
 * in the mouth on desktop (sad, sick, …) land in NEUTRAL here — the
 * native renderer draws eyes only.
 */
enum class BotAvatarFace {
    NEUTRAL, HAPPY, LAUGHING, SLEEPY, SURPRISED, SUSPICIOUS, ANGRY, INLOVE, DAZZLED, CALM,
}

/**
 * Worn accessory, parsed from the third segment of the dotted backend
 * variant. Names match the desktop catalogue one-to-one. An accessory
 * comes ONLY from that segment — never from the id hash (desktop rule).
 */
enum class BotAvatarAccessory {
    NONE, CAP, CROWN, PARTY, BOW, HEADPHONES, HALO, ANTENNA, GLASSES, SHADES,
}

/** A bot's full parsed look: body shape + face + accessory. */
data class BotAvatarLook(
    val variant: BotAvatarVariant,
    val face: BotAvatarFace,
    val accessory: BotAvatarAccessory,
)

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
fun botAvatarVariant(botId: String, variantName: String? = null): BotAvatarVariant =
    parseBotAvatarLook(botId, variantName).variant

/**
 * Desktop shape names (BotAvatar.tsx `BOT_AVATAR_SHAPES`) folded onto
 * the nearest native silhouette.
 */
private val DESKTOP_SHAPE_MAP: Map<String, BotAvatarVariant> = mapOf(
    "blob" to BotAvatarVariant.BLOB,
    "pebble" to BotAvatarVariant.AMOEBA,
    "squircle" to BotAvatarVariant.SQUIRCLE,
    "tablet" to BotAvatarVariant.SQUIRCLE,
    "capsule" to BotAvatarVariant.OVAL,
    "cylinder" to BotAvatarVariant.SQUIRCLE,
    "hex" to BotAvatarVariant.GEM,
    "dome" to BotAvatarVariant.DROP,
    "arch" to BotAvatarVariant.HAT,
    "nova" to BotAvatarVariant.STAR,
    "square" to BotAvatarVariant.SQUIRCLE,
    "diamond" to BotAvatarVariant.GEM,
    "pentagon" to BotAvatarVariant.GEM,
    "octagon" to BotAvatarVariant.GEM,
    "heart" to BotAvatarVariant.PUFF,
    "sun" to BotAvatarVariant.STAR,
    "bloom" to BotAvatarVariant.FLOWER,
    "ellipse" to BotAvatarVariant.OVAL,
    "pill" to BotAvatarVariant.OVAL,
    "pear" to BotAvatarVariant.DROP,
    "goo" to BotAvatarVariant.BLOB,
)

/**
 * Legacy shape names (BotAvatar.tsx `LEGACY_SHAPE_MAP` sources) folded
 * onto native silhouettes. The words that named no silhouette at all
 * on desktop (camera, clapper, bell, play, scissors, music, smile,
 * grin, sleepy, happy, bean, shield) fall back to BLOB.
 */
private val LEGACY_SHAPE_MAP: Map<String, BotAvatarVariant> = mapOf(
    "circle" to BotAvatarVariant.BLOB,
    "triangle" to BotAvatarVariant.GEM,
    "hexagon" to BotAvatarVariant.GEM,
    "droplet" to BotAvatarVariant.DROP,
    "amoeba" to BotAvatarVariant.AMOEBA,
    "wave" to BotAvatarVariant.WAVE,
    "puff" to BotAvatarVariant.PUFF,
    "oval" to BotAvatarVariant.OVAL,
    "drop" to BotAvatarVariant.DROP,
    "hat" to BotAvatarVariant.HAT,
    "flower" to BotAvatarVariant.FLOWER,
    "star" to BotAvatarVariant.STAR,
    "robot" to BotAvatarVariant.SQUIRCLE,
    "ghost" to BotAvatarVariant.DROP,
    "flame" to BotAvatarVariant.DROP,
    "egg" to BotAvatarVariant.DROP,
    "gem" to BotAvatarVariant.GEM,
    "cloud" to BotAvatarVariant.CLOUD,
    "teardrop" to BotAvatarVariant.DROP,
    "leaf" to BotAvatarVariant.DROP,
    "chart" to BotAvatarVariant.SQUIRCLE,
    "pen" to BotAvatarVariant.OVAL,
    "crystal" to BotAvatarVariant.SQUIRCLE,
    "wedge" to BotAvatarVariant.GEM,
    "camera" to BotAvatarVariant.BLOB,
    "clapper" to BotAvatarVariant.BLOB,
    "bell" to BotAvatarVariant.BLOB,
    "play" to BotAvatarVariant.BLOB,
    "scissors" to BotAvatarVariant.BLOB,
    "music" to BotAvatarVariant.BLOB,
    "smile" to BotAvatarVariant.BLOB,
    "grin" to BotAvatarVariant.BLOB,
    "sleepy" to BotAvatarVariant.BLOB,
    "happy" to BotAvatarVariant.BLOB,
    "bean" to BotAvatarVariant.BLOB,
    "shield" to BotAvatarVariant.BLOB,
)

/** Desktop face names (`BOT_AVATAR_FACES`) folded onto native faces. */
private val BOT_AVATAR_FACE_MAP: Map<String, BotAvatarFace> = mapOf(
    "neutral" to BotAvatarFace.NEUTRAL,
    "attentive" to BotAvatarFace.NEUTRAL,
    "curious" to BotAvatarFace.NEUTRAL,
    "proud" to BotAvatarFace.NEUTRAL,
    "shy" to BotAvatarFace.NEUTRAL,
    "playful" to BotAvatarFace.NEUTRAL,
    "determined" to BotAvatarFace.NEUTRAL,
    // Mouth-only differences on desktop; eyes stay neutral here.
    "sad" to BotAvatarFace.NEUTRAL,
    "sick" to BotAvatarFace.NEUTRAL,
    "happy" to BotAvatarFace.HAPPY,
    "laughing" to BotAvatarFace.LAUGHING,
    "celebrate" to BotAvatarFace.LAUGHING,
    "excited" to BotAvatarFace.LAUGHING,
    "sleepy" to BotAvatarFace.SLEEPY,
    "dreamy" to BotAvatarFace.SLEEPY,
    "zen" to BotAvatarFace.CALM,
    "surprised" to BotAvatarFace.SURPRISED,
    "amazed" to BotAvatarFace.SURPRISED,
    "scared" to BotAvatarFace.SURPRISED,
    "panicked" to BotAvatarFace.SURPRISED,
    "suspicious" to BotAvatarFace.SUSPICIOUS,
    "unimpressed" to BotAvatarFace.SUSPICIOUS,
    "sly" to BotAvatarFace.SUSPICIOUS,
    "mocking" to BotAvatarFace.SUSPICIOUS,
    "confused" to BotAvatarFace.SUSPICIOUS,
    "angry" to BotAvatarFace.ANGRY,
    "furious" to BotAvatarFace.ANGRY,
    "disgusted" to BotAvatarFace.ANGRY,
    "inlove" to BotAvatarFace.INLOVE,
    "dazzled" to BotAvatarFace.DAZZLED,
)

/** Faces implied by a few legacy bare words (desktop LEGACY_FACE_MAP). */
private val LEGACY_FACE_MAP: Map<String, BotAvatarFace> = mapOf(
    "smile" to BotAvatarFace.HAPPY,
    "grin" to BotAvatarFace.LAUGHING,
    "sleepy" to BotAvatarFace.SLEEPY,
    "happy" to BotAvatarFace.HAPPY,
)

/**
 * Parse the backend `avatar_variant` into a full look.
 *
 * The variant is dotted: segment 1 = shape, 2 = face, 3 = accessory
 * ("blob.neutral.crown"). Shape matching is case-insensitive and tries,
 * in order: native enum names, desktop shape names, legacy names.
 * When the shape segment names nothing known, the shape falls back to
 * the id hash exactly as before. Face and accessory degrade leniently
 * (unknown/missing face → NEUTRAL, unknown/missing accessory → NONE);
 * the accessory is read from segment 3 only, never hashed.
 */
fun parseBotAvatarLook(botId: String, variantName: String? = null): BotAvatarLook {
    val segments = variantName
        ?.split(".")
        ?.map { it.trim().lowercase() }
        .orEmpty()
    val shapeKey = segments.getOrNull(0)?.takeIf { it.isNotEmpty() }
    val variant = when {
        shapeKey == null -> null
        else -> BotAvatarVariant.entries.firstOrNull { it.name.lowercase() == shapeKey }
            ?: DESKTOP_SHAPE_MAP[shapeKey]
            ?: LEGACY_SHAPE_MAP[shapeKey]
    } ?: run {
        val variants = BotAvatarVariant.entries
        variants[abs(djb2(botId)) % variants.size]
    }
    val faceKey = segments.getOrNull(1)?.takeIf { it.isNotEmpty() }
    val face = faceKey?.let { BOT_AVATAR_FACE_MAP[it] }
        ?: shapeKey?.let { LEGACY_FACE_MAP[it] }
        ?: BotAvatarFace.NEUTRAL
    val accessoryKey = segments.getOrNull(2)?.takeIf { it.isNotEmpty() }
    val accessory = accessoryKey?.let { key ->
        BotAvatarAccessory.entries.firstOrNull { it.name.lowercase() == key }
    } ?: BotAvatarAccessory.NONE
    return BotAvatarLook(variant = variant, face = face, accessory = accessory)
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
    val look = parseBotAvatarLook(botId, variantName)
    val variant = look.variant
    val bodyColor = botAvatarBodyColor(botId, colorHex)
    val eyeColor = eyeColorForBody(bodyColor)
    val density = LocalDensity.current
    // Reduced motion: render the avatar statically, like the desktop does.
    // (The infinite transition below still ticks, but none of its values
    // are applied when [effectiveAnimated] is false.)
    val effectiveAnimated = animated && !isReducedMotion()
    val transition = rememberInfiniteTransition(label = "bot-avatar")

    // --- blink + idle antics ---------------------------------------------------
    // Randomized like the desktop: wait 2.2–6.5s, shut in 90ms, reopen in
    // 130ms, ~20% of the time blink twice. The loop runs for the whole
    // composition lifetime, seeded from the bot id so a roster of
    // avatars never blinks in sync. Reduced motion: no loop, eyes open.
    val blinkAnim = remember { Animatable(1f) }
    // Idle gaze: -1..1 horizontal eye glance; idle tilt: body lean in
    // degrees. Both stay 0 while THINKING (rock + dart own that state).
    val gazeAnim = remember { Animatable(0f) }
    val tiltAnim = remember { Animatable(0f) }
    LaunchedEffect(effectiveAnimated, botId) {
        if (!effectiveAnimated) {
            blinkAnim.snapTo(1f)
            return@LaunchedEffect
        }
        val rng = Random(djb2(botId).toLong())
        delay(rng.nextLong(0L, 1_500L))
        while (true) {
            delay(rng.nextLong(2_200L, 6_500L))
            blinkAnim.animateTo(0.08f, tween(durationMillis = 90))
            blinkAnim.animateTo(1f, tween(durationMillis = 130))
            if (rng.nextFloat() < 0.2f) {
                delay(180L)
                blinkAnim.animateTo(0.08f, tween(durationMillis = 90))
                blinkAnim.animateTo(1f, tween(durationMillis = 130))
            }
        }
    }
    LaunchedEffect(effectiveAnimated, botId, status) {
        if (!effectiveAnimated || status != BotAvatarStatus.IDLE) {
            gazeAnim.snapTo(0f)
            tiltAnim.snapTo(0f)
            return@LaunchedEffect
        }
        val rng = Random(djb2(botId).toLong() * 31L + 7L)
        delay(rng.nextLong(3_000L, 8_000L))
        while (true) {
            delay(rng.nextLong(9_000L, 17_000L))
            // Glance aside: 600ms out, hold, 600ms back. No bounce —
            // the body never translates vertically for an antic.
            val dir = if (rng.nextBoolean()) 1f else -1f
            gazeAnim.animateTo(dir, tween(durationMillis = 600, easing = BoomEasing.Standard))
            delay(rng.nextLong(500L, 1_400L))
            gazeAnim.animateTo(0f, tween(durationMillis = 600, easing = BoomEasing.Standard))
            // Occasionally lean the whole body ±2° for ~900ms.
            if (rng.nextFloat() < 0.5f) {
                delay(rng.nextLong(800L, 2_500L))
                tiltAnim.animateTo(dir * 2f, tween(durationMillis = 450, easing = BoomEasing.Standard))
                delay(250L)
                tiltAnim.animateTo(0f, tween(durationMillis = 450, easing = BoomEasing.Standard))
            }
        }
    }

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
    // Idle antic lean rides on top of the variant's own transform.
    if (effectiveAnimated && status == BotAvatarStatus.IDLE) {
        rotation += tiltAnim.value
    }
    val eyeDartDp = if (effectiveAnimated && status == BotAvatarStatus.THINKING) 4f * dart else 0f
    val eyeDriftDp = if (effectiveAnimated && status == BotAvatarStatus.IDLE) 1.5f * drift else 0f
    val eyeGazeDp = if (effectiveAnimated && status == BotAvatarStatus.IDLE) 2.4f * gazeAnim.value else 0f
    val eyeBlink = if (effectiveAnimated) blinkAnim.value else 1f

    // Dp → px factors, computed once outside the draw scope.
    val transXPx = with(density) { transXDp.dp.toPx() }
    val transYPx = with(density) { transYDp.dp.toPx() }
    val eyeDartPx = with(density) { eyeDartDp.dp.toPx() } + with(density) { eyeDriftDp.dp.toPx() } +
        with(density) { eyeGazeDp.dp.toPx() }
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
            // Layout: [leftX, rightX, y, rx, ry]. (The pre-parity code
            // indexed this with a stride of 4, reading past the end of
            // the array for the right eye — fixed here to the real
            // layout while reworking the eye drawing.)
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
            // Face shaping: how the parsed face deforms the plain ovals.
            // scaleY multiplies the blink; tilt rotates each eye around
            // its own centre (mirrored per side); scale grows both radii.
            val faceEyeScaleY = when (look.face) {
                BotAvatarFace.SLEEPY, BotAvatarFace.CALM -> 0.25f
                BotAvatarFace.SUSPICIOUS -> 0.55f
                else -> 1f
            }
            val faceEyeScale = when (look.face) {
                BotAvatarFace.SURPRISED -> 1.3f
                BotAvatarFace.DAZZLED -> 1.25f
                else -> 1f
            }
            fun faceEyeTilt(i: Int): Float = when (look.face) {
                // Brows-in: inner ends dive toward the middle.
                BotAvatarFace.ANGRY -> if (i == 0) 30f else -30f
                // Happy arc: eyes tip toward each other.
                BotAvatarFace.HAPPY, BotAvatarFace.LAUGHING -> if (i == 0) -18f else 18f
                else -> 0f
            }
            fun heartPath(cx: Float, cy: Float, w: Float, h: Float): Path = Path().apply {
                moveTo(cx, cy + h * 0.42f)
                cubicTo(cx - w * 0.58f, cy + h * 0.02f, cx - w * 0.5f, cy - h * 0.44f, cx, cy - h * 0.13f)
                cubicTo(cx + w * 0.5f, cy - h * 0.44f, cx + w * 0.58f, cy + h * 0.02f, cx, cy + h * 0.42f)
                close()
            }
            fun star4Path(cx: Float, cy: Float, r: Float): Path = Path().apply {
                val inner = r * 0.34f
                moveTo(cx, cy - r)
                lineTo(cx + inner, cy - inner)
                lineTo(cx + r, cy)
                lineTo(cx + inner, cy + inner)
                lineTo(cx, cy + r)
                lineTo(cx - inner, cy + inner)
                lineTo(cx - r, cy)
                lineTo(cx - inner, cy - inner)
                close()
            }

            for (i in 0..1) {
                val o = Offset(px(eyes[i]) + eyeDartPx, py(eyes[2]))
                val rx = eyes[3] * u * faceEyeScale
                val ry = eyes[4] * u * faceEyeScale
                withTransform({
                    rotate(faceEyeTilt(i), pivot = o)
                    scale(scaleX = 1f, scaleY = eyeBlink * faceEyeScaleY, pivot = o)
                }) {
                    when (look.face) {
                        BotAvatarFace.INLOVE -> drawPath(
                            path = heartPath(o.x, o.y, rx * 2.1f, ry * 2.1f),
                            color = eyeColor,
                        )
                        BotAvatarFace.DAZZLED -> {
                            drawPath(path = star4Path(o.x, o.y, maxOf(rx, ry) * 1.15f), color = eyeColor)
                            // Oversized catch-light sells the sparkle.
                            drawCircle(
                                color = Color.White.copy(alpha = 0.95f),
                                radius = maxOf(1.4f, rx * 0.34f),
                                center = o + Offset(-rx * 0.3f, -ry * 0.32f),
                            )
                        }
                        else -> {
                            drawOval(
                                color = eyeColor,
                                topLeft = o - Offset(rx, ry),
                                size = Size(rx * 2f, ry * 2f),
                            )
                            // Glossy catch-light dot — sells the 3D, alive feel.
                            drawCircle(
                                color = Color.White.copy(alpha = 0.9f),
                                radius = maxOf(1.1f, rx * 0.3f),
                                center = o + Offset(-rx * 0.32f, -ry * 0.34f),
                            )
                        }
                    }
                }
            }

            // --- accessory ---------------------------------------------------
            // Drawn over the finished body + eyes, in viewBox coords.
            // Hats/headphones/halo/antenna anchor near the top of the
            // 64-box (a fixed anchor — native silhouettes share roughly
            // the same crown line); glasses/shades anchor on the eye
            // centres and so track every variant's eye config.
            val ink = eyeColor
            val gold = Color(0xFFF0B429)
            val darkerBody = shadeOf(bodyColor, -0.28f)
            when (look.accessory) {
                BotAvatarAccessory.NONE -> Unit
                BotAvatarAccessory.CROWN -> {
                    val crown = Path().apply {
                        moveTo(px(22f), py(17f))
                        lineTo(px(22f), py(7f))
                        lineTo(px(27f), py(12.5f))
                        lineTo(px(32f), py(5f))
                        lineTo(px(37f), py(12.5f))
                        lineTo(px(42f), py(7f))
                        lineTo(px(42f), py(17f))
                        close()
                    }
                    drawPath(crown, gold)
                    drawRoundRect(
                        color = shadeOf(gold, -0.18f),
                        topLeft = Offset(px(22f), py(15f)),
                        size = Size(20f * u, 2.6f * u),
                        cornerRadius = CornerRadius(1.3f * u),
                    )
                }
                BotAvatarAccessory.CAP -> {
                    val dome = Path().apply {
                        moveTo(px(20f), py(18f))
                        arcTo(
                            rect = Rect(
                                offset = Offset(px(20f), py(6f)),
                                size = Size(24f * u, 24f * u),
                            ),
                            startAngleDegrees = 180f,
                            sweepAngleDegrees = 180f,
                            forceMoveTo = false,
                        )
                        close()
                    }
                    drawPath(dome, darkerBody)
                    // Brim sticking out to the right.
                    drawRoundRect(
                        color = darkerBody,
                        topLeft = Offset(px(38f), py(16.8f)),
                        size = Size(13f * u, 3.6f * u),
                        cornerRadius = CornerRadius(1.8f * u),
                    )
                }
                BotAvatarAccessory.PARTY -> {
                    val cone = Path().apply {
                        moveTo(px(32f), py(2f))
                        lineTo(px(24f), py(20f))
                        lineTo(px(40f), py(20f))
                        close()
                    }
                    drawPath(cone, Color(0xFFF97316))
                    clipPath(cone) {
                        drawRect(
                            color = Color.White.copy(alpha = 0.45f),
                            topLeft = Offset(px(24f), py(9f)),
                            size = Size(16f * u, 2.6f * u),
                        )
                        drawRect(
                            color = Color.White.copy(alpha = 0.45f),
                            topLeft = Offset(px(24f), py(14.5f)),
                            size = Size(16f * u, 2.6f * u),
                        )
                    }
                    drawCircle(color = Color.White, radius = 2.1f * u, center = Offset(px(32f), py(2.6f)))
                }
                BotAvatarAccessory.BOW -> {
                    val bowColor = Color(0xFFEC4899)
                    val left = Path().apply {
                        moveTo(px(32f), py(20f)); lineTo(px(19f), py(13.5f)); lineTo(px(19f), py(26.5f)); close()
                    }
                    val right = Path().apply {
                        moveTo(px(32f), py(20f)); lineTo(px(45f), py(13.5f)); lineTo(px(45f), py(26.5f)); close()
                    }
                    drawPath(left, bowColor)
                    drawPath(right, bowColor)
                    drawCircle(color = shadeOf(bowColor, -0.2f), radius = 2.7f * u, center = Offset(px(32f), py(20f)))
                }
                BotAvatarAccessory.HEADPHONES -> {
                    drawArc(
                        color = ink,
                        startAngle = 180f,
                        sweepAngle = 180f,
                        useCenter = false,
                        topLeft = Offset(px(32f) - 15.5f * u, py(32f) - 15.5f * u),
                        size = Size(31f * u, 31f * u),
                        style = Stroke(width = 2.6f * u, cap = StrokeCap.Round),
                    )
                    for (padX in listOf(14.8f, 44.7f)) {
                        drawRoundRect(
                            color = ink,
                            topLeft = Offset(px(padX), py(29f)),
                            size = Size(4.5f * u, 9.5f * u),
                            cornerRadius = CornerRadius(2.2f * u),
                        )
                    }
                }
                BotAvatarAccessory.HALO -> {
                    drawOval(
                        color = gold,
                        topLeft = Offset(px(32f) - 9f * u, py(5.5f) - 2.2f * u),
                        size = Size(18f * u, 4.4f * u),
                        style = Stroke(width = 1.8f * u),
                    )
                }
                BotAvatarAccessory.ANTENNA -> {
                    drawLine(
                        color = ink,
                        start = Offset(px(32f), py(11f)),
                        end = Offset(px(32f), py(3.5f)),
                        strokeWidth = 1.6f * u,
                        cap = StrokeCap.Round,
                    )
                    drawCircle(color = gold, radius = 2.2f * u, center = Offset(px(32f), py(3.2f)))
                }
                BotAvatarAccessory.GLASSES -> {
                    val cy = py(eyes[2])
                    for (i in 0..1) {
                        drawCircle(
                            color = ink,
                            radius = eyes[3] * u * 1.6f,
                            center = Offset(px(eyes[i]), cy),
                            style = Stroke(width = 1.5f * u),
                        )
                    }
                    drawLine(
                        color = ink,
                        start = Offset(px(eyes[0]) + eyes[3] * u * 1.6f, cy),
                        end = Offset(px(eyes[1]) - eyes[3] * u * 1.6f, cy),
                        strokeWidth = 1.5f * u,
                    )
                }
                BotAvatarAccessory.SHADES -> {
                    val cy = py(eyes[2])
                    for (i in 0..1) {
                        val w = eyes[3] * u * 3.4f
                        val h = eyes[4] * u * 2.3f
                        drawRoundRect(
                            color = Color(0xFF18181B).copy(alpha = 0.92f),
                            topLeft = Offset(px(eyes[i]) - w / 2f, cy - h / 2f),
                            size = Size(w, h),
                            cornerRadius = CornerRadius(2f * u),
                        )
                    }
                    // Bridge as a line: the wide lenses can nearly touch,
                    // so a rect here could end up with negative width.
                    drawLine(
                        color = Color(0xFF18181B).copy(alpha = 0.92f),
                        start = Offset(px(eyes[0]) + eyes[3] * u * 1.7f, cy),
                        end = Offset(px(eyes[1]) - eyes[3] * u * 1.7f, cy),
                        strokeWidth = 1.6f * u,
                    )
                }
            }
        }
    }
}
