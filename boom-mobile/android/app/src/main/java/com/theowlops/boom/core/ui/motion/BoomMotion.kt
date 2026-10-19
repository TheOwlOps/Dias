package com.theowlops.boom.core.ui.motion

import android.provider.Settings
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.SpringSpec
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.hapticfeedback.HapticFeedback
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.unit.IntOffset

/**
 * Centralized animation durations (in milliseconds) for the Boom app.
 *
 * Every screen-level animation should reference these constants instead of
 * hard-coding its own duration, so the whole app moves with one rhythm.
 */
object BoomMotion {
    /** Bottom-tab content switch transition. */
    const val TabSwitch = 300

    /** Chat message slide/fade entrance. */
    const val MessageEnter = 250

    /** Press / ripple feedback on tappable surfaces. */
    const val Press = 100

    /** Dialog / bottom-sheet entrance. */
    const val DialogEnter = 200

    /** Delay step between staggered list-item entrances. */
    const val StaggerStep = 60

    /** One full sweep of the shimmer loading effect. */
    const val Shimmer = 1200
}

/**
 * Shared easing curves for the Boom app.
 */
object BoomEasing {
    /** Default easing for most transitions (Material standard). */
    val Standard: Easing = FastOutSlowInEasing

    /** Emphasized easing for entrances that should feel expressive. */
    val Emphasized: Easing = CubicBezierEasing(0.05f, 0.7f, 0.1f, 1f)

    /**
     * Bouncy spring for playful motion (avatar hops, send-button pops).
     * Returned fresh on each call because [SpringSpec] is stateful per animation.
     */
    fun <T> springBouncy(): SpringSpec<T> = spring(dampingRatio = 0.6f, stiffness = 400f)
}

/**
 * Animation spec for bottom-tab content switches (alpha / progress as [Float]).
 */
fun tabSwitchSpec(): FiniteAnimationSpec<Float> =
    tween(durationMillis = BoomMotion.TabSwitch, easing = BoomEasing.Standard)

/**
 * Animation spec for chat-message entrances (slide offset as [IntOffset]).
 */
fun messageEnterSpec(): FiniteAnimationSpec<IntOffset> =
    tween(durationMillis = BoomMotion.MessageEnter, easing = BoomEasing.Emphasized)

/**
 * Centralized haptic feedback for the Boom app.
 *
 * Pass the ambient [HapticFeedback] (from [androidx.compose.ui.platform.LocalHapticFeedback])
 * — the wrappers map each app event to the matching [HapticFeedbackType].
 */
object BoomHaptics {
    /** Light tick when the user switches bottom tabs. */
    fun tabSwitch(haptics: HapticFeedback) {
        haptics.performHapticFeedback(HapticFeedbackType.TextHandleMove)
    }

    /** Confirming buzz when a message is sent. */
    fun send(haptics: HapticFeedback) {
        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
    }

    /** Confirming buzz when an action completes successfully. */
    fun success(haptics: HapticFeedback) {
        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
    }

    /** Warning buzz when an action fails. */
    fun error(haptics: HapticFeedback) {
        haptics.performHapticFeedback(HapticFeedbackType.Reject)
    }
}

/**
 * Returns true when the user has disabled system animations
 * ([Settings.Global.ANIMATOR_DURATION_SCALE] is 0).
 *
 * Usage: call from inside a `@Composable`. When true, skip entrance
 * animations and jump straight to the final state:
 *
 * ```
 * val reduced = isReducedMotion()
 * val alpha by animateFloatAsState(
 *     targetValue = 1f,
 *     animationSpec = if (reduced) tween(0) else tabSwitchSpec(),
 * )
 * ```
 */
@Composable
fun isReducedMotion(): Boolean {
    val context = LocalContext.current
    return remember {
        Settings.Global.getFloat(
            context.contentResolver,
            Settings.Global.ANIMATOR_DURATION_SCALE,
            1f,
        ) == 0f
    }
}
