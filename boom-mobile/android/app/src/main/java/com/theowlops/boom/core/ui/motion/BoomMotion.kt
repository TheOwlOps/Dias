package com.theowlops.boom.core.ui.motion

import android.provider.Settings
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.Easing
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.SnapSpec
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
 * These mirror the desktop motion tokens (boom-desktop/src/tokens/theme.css)
 * one-to-one, so mobile and desktop move with the same rhythm:
 * feedback 100, press 120, enter-sm 180, exit-sm 150, reveal/enter 250,
 * panel 300, modal 300 in / 200 out, move 250. Every screen should take its
 * specs from here (via [BoomEasing] / the spec helpers below) instead of
 * hard-coding durations.
 */
object BoomMotion {
    /** Immediate feedback (send-button state, small highlights). */
    const val Feedback = 100

    /** Press feedback on tappable surfaces. */
    const val Press = 120

    /** Small entrances (chips, inline errors, card color shifts). */
    const val EnterSm = 180

    /** Small exits. */
    const val ExitSm = 150

    /** Standard entrance: messages, cards, step content. */
    const val Enter = 250

    /** Reveal under reduced motion: collapses to a plain fade of this length. */
    const val Reveal = 250

    /** Panels and tab/screen switches. */
    const val Panel = 300

    /** Dialog entrance. */
    const val Modal = 300

    /** Dialog exit (shorter, accelerating — desktop --motion-modal-exit). */
    const val ModalExit = 200

    /** Movement of an element across the screen. */
    const val Move = 250

    /** Delay step between staggered list-item entrances. */
    const val StaggerStep = 60

    /** One full sweep of the shimmer loading effect. */
    const val Shimmer = 1200
}

/**
 * Shared easing curves, mirroring the desktop curves:
 * entrances use easeOutQuint `cubic-bezier(0.23, 1, 0.32, 1)`, exits use the
 * emphasized-accelerate curve `cubic-bezier(0.3, 0, 0.8, 0.15)`, panels use
 * `cubic-bezier(0.2, 0, 0, 1)`.
 */
object BoomEasing {
    /** Default entrance easing (desktop easeOutQuint). */
    val Standard: Easing = CubicBezierEasing(0.23f, 1f, 0.32f, 1f)

    /** Exit easing (desktop emphasized-accelerate). */
    val Exit: Easing = CubicBezierEasing(0.3f, 0f, 0.8f, 0.15f)

    /** Panel / screen-switch easing. */
    val Panel: Easing = CubicBezierEasing(0.2f, 0f, 0f, 1f)

    /**
     * The desktop panel spring as a Compose spring: visual duration ≈0.35s
     * with **bounce 0** — critically damped, so entrances settle without
     * overshoot. Returned fresh on each call because [SpringSpec] is
     * stateful per animation.
     */
    fun <T> springPanel(): SpringSpec<T> = spring(dampingRatio = 1f, stiffness = 250f)
}

/**
 * Animation spec for tab/screen switches (alpha / progress as [Float]).
 * Desktop panel motion: 300ms with the panel curve.
 */
fun tabSwitchSpec(): FiniteAnimationSpec<Float> =
    tween(durationMillis = BoomMotion.Panel, easing = BoomEasing.Panel)

/**
 * Animation spec for chat-message entrances (slide offset as [IntOffset]).
 */
fun messageEnterSpec(): FiniteAnimationSpec<IntOffset> =
    tween(durationMillis = BoomMotion.Enter, easing = BoomEasing.Standard)

/** Animation spec for dialog entrances (scale/alpha as [Float]): the panel spring. */
fun dialogEnterSpec(): FiniteAnimationSpec<Float> = BoomEasing.springPanel()

/** Animation spec for dialog exits: 200ms, accelerating. */
fun dialogExitSpec(): FiniteAnimationSpec<Float> =
    tween(durationMillis = BoomMotion.ModalExit, easing = BoomEasing.Exit)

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
        // HapticFeedbackType.Reject does not exist in the Compose UI
        // version this module resolves; LongPress is the closest signal.
        haptics.performHapticFeedback(HapticFeedbackType.LongPress)
    }
}

/**
 * Returns true when the user has disabled system animations
 * ([Settings.Global.ANIMATOR_DURATION_SCALE] is 0) — the Android equivalent
 * of the desktop's `prefers-reduced-motion`.
 *
 * Usage: call from inside a `@Composable`. When true, entrance animations
 * collapse: use [motionSpec] to swap a spec for a snap, and gate infinite
 * (ambient) animations off entirely:
 *
 * ```
 * val reduced = isReducedMotion()
 * val alpha by animateFloatAsState(
 *     targetValue = 1f,
 *     animationSpec = motionSpec(tabSwitchSpec()),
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

/**
 * Returns [spec] unchanged, or a [SnapSpec] when reduced motion is on —
 * the mobile counterpart of the desktop token layer collapsing every
 * motion token to ~0 under `prefers-reduced-motion`.
 */
@Composable
fun <T> motionSpec(spec: FiniteAnimationSpec<T>): FiniteAnimationSpec<T> =
    if (isReducedMotion()) SnapSpec() else spec
