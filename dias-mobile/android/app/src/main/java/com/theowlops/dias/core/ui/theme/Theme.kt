package com.theowlops.dias.core.ui.theme

import androidx.compose.animation.animateColorAsState
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.tween
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Shapes
import androidx.compose.material3.Typography
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.lightColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

// ---------------------------------------------------------------------------
// Dias palette — mirrors the desktop design tokens
// (dias-desktop/src/tokens/theme.css) one-to-one:
//   dark:  --bg #000000, --surface #0e0e0e, --surface-2 #1a1a1a,
//          --surface-3 #242424, --surface-4 #2e2e2e, --text #f5f5f5,
//          --text-2 white 64%, --border white 9%, --accent #ffffff,
//          --bubble-user #5a5a5a / ink #f5f5f5, --danger #ff453a.
//   light: --bg #fcfcfc, --surface #ffffff, --surface-2 #f0f0ef,
//          --text #0f0f0f, --accent #0f0f0f, --bubble-user #1c1c1c.
// Purple is NOT the accent: on desktop it exists only as the status color
// --status-working #a882ff, exposed here as [DiasWorking].
// ---------------------------------------------------------------------------

/** Desktop --status-working: the "bot is working" signal color. */
val DiasWorking = Color(0xFFA882FF)

/** Desktop --success. */
val DiasSuccess = Color(0xFF30D158)

/** Desktop --warning: paused states, non-fatal cautions. */
val DiasWarning = Color(0xFFFF9F0A)

/**
 * Mobile user chat bubble (dark theme): white bubble with black ink,
 * matching the PWA per Son's decision 2026-11-26. This is a mobile-only
 * decision — the desktop --bubble-user token stays #5a5a5a, and the
 * shared [primaryContainer] token (also used for the selected provider
 * card) is deliberately left unchanged.
 */
val DiasBubbleUser = Color(0xFFF5F5F5)

/** Ink (text) color on [DiasBubbleUser]. */
val DiasBubbleUserInk = Color(0xFF000000)

// --- Dark (default) ---
private val DiasDarkAccent = Color(0xFFFFFFFF)
private val DiasDarkOnAccent = Color(0xFF0F0F0F)
private val DiasDarkBackground = Color(0xFF000000)
private val DiasDarkSurface = Color(0xFF0E0E0E)
private val DiasDarkSurfaceVariant = Color(0xFF1A1A1A)
private val DiasDarkSurfaceContainer = Color(0xFF242424)
private val DiasDarkSurfaceHighest = Color(0xFF2E2E2E)
private val DiasDarkOnSurface = Color(0xFFF5F5F5)
private val DiasDarkOnSurfaceVariant = Color.White.copy(alpha = 0.64f)
private val DiasDarkOutline = Color.White.copy(alpha = 0.14f)
private val DiasDarkOutlineVariant = Color.White.copy(alpha = 0.09f)
private val DiasDarkError = Color(0xFFFF453A)

// --- Light ---
private val DiasLightAccent = Color(0xFF0F0F0F)
private val DiasLightOnAccent = Color(0xFFFFFFFF)
private val DiasLightBackground = Color(0xFFFCFCFC)
private val DiasLightSurface = Color(0xFFFFFFFF)
private val DiasLightSurfaceVariant = Color(0xFFF0F0EF)
private val DiasLightOnSurface = Color(0xFF0F0F0F)
private val DiasLightOnSurfaceVariant = Color.Black.copy(alpha = 0.64f)
private val DiasLightOutline = Color.Black.copy(alpha = 0.14f)
private val DiasLightOutlineVariant = Color.Black.copy(alpha = 0.08f)
// Desktop's light theme renders semantic colors monochrome; a readable red
// is kept here because Material error also drives text-field error states.
private val DiasLightError = Color(0xFFBA1A1A)

private val DiasDarkColorScheme = darkColorScheme(
    primary = DiasDarkAccent,
    onPrimary = DiasDarkOnAccent,
    primaryContainer = Color(0xFF5A5A5A), // --bubble-user
    onPrimaryContainer = Color(0xFFF5F5F5), // --bubble-user-ink
    secondary = DiasDarkAccent,
    onSecondary = DiasDarkOnAccent,
    secondaryContainer = DiasDarkSurfaceContainer,
    onSecondaryContainer = DiasDarkOnSurface,
    tertiary = DiasDarkAccent,
    onTertiary = DiasDarkOnAccent,
    tertiaryContainer = DiasDarkSurfaceContainer,
    onTertiaryContainer = DiasDarkOnSurface,
    background = DiasDarkBackground,
    onBackground = DiasDarkOnSurface,
    surface = DiasDarkSurface,
    onSurface = DiasDarkOnSurface,
    surfaceVariant = DiasDarkSurfaceVariant,
    onSurfaceVariant = DiasDarkOnSurfaceVariant,
    surfaceContainer = DiasDarkSurfaceVariant,
    surfaceContainerLow = DiasDarkSurface,
    surfaceContainerHigh = DiasDarkSurfaceContainer,
    surfaceContainerHighest = DiasDarkSurfaceHighest,
    outline = DiasDarkOutline,
    outlineVariant = DiasDarkOutlineVariant,
    error = DiasDarkError,
    onError = Color.White,
)

private val DiasLightColorScheme = lightColorScheme(
    primary = DiasLightAccent,
    onPrimary = DiasLightOnAccent,
    primaryContainer = Color(0xFF1C1C1C), // --bubble-user (light)
    onPrimaryContainer = Color(0xFFF5F5F5), // --bubble-user-ink
    secondary = DiasLightAccent,
    onSecondary = DiasLightOnAccent,
    secondaryContainer = DiasLightSurfaceVariant,
    onSecondaryContainer = DiasLightOnSurface,
    tertiary = DiasLightAccent,
    onTertiary = DiasLightOnAccent,
    tertiaryContainer = DiasLightSurfaceVariant,
    onTertiaryContainer = DiasLightOnSurface,
    background = DiasLightBackground,
    onBackground = DiasLightOnSurface,
    surface = DiasLightSurface,
    onSurface = DiasLightOnSurface,
    surfaceVariant = DiasLightSurfaceVariant,
    onSurfaceVariant = DiasLightOnSurfaceVariant,
    surfaceContainer = DiasLightSurfaceVariant,
    surfaceContainerLow = DiasLightSurface,
    surfaceContainerHigh = DiasLightSurface,
    surfaceContainerHighest = DiasLightSurfaceVariant,
    outline = DiasLightOutline,
    outlineVariant = DiasLightOutlineVariant,
    error = DiasLightError,
    onError = Color.White,
)

// ---------------------------------------------------------------------------
// Shapes — synced with chat UI: 16dp cards, 20dp chat bubbles.
// ---------------------------------------------------------------------------
val DiasShapes = Shapes(
    extraSmall = RoundedCornerShape(8.dp),
    small = RoundedCornerShape(12.dp),
    medium = RoundedCornerShape(16.dp), // cards
    large = RoundedCornerShape(20.dp), // chat bubbles
    extraLarge = RoundedCornerShape(28.dp),
)

/** Corner radius for chat message bubbles (matches desktop). */
val DiasBubbleShape = RoundedCornerShape(20.dp)

/** Corner radius for cards. */
val DiasCardShape = RoundedCornerShape(16.dp)

// ---------------------------------------------------------------------------
// Typography — Dias's own type scale (STUDY mobile-ux-redesign §4.0),
// one source of truth shared with the PWA: screen titles 20sp/700,
// roster names 16sp/600, chat body 16sp at line-height 1.55, secondary
// 14sp, section labels 12sp/600 uppercase, captions 12sp.
// ---------------------------------------------------------------------------
private val DiasTypography: Typography
    @Composable
    get() {
        val base = MaterialTheme.typography
        return Typography(
            displayLarge = base.displayLarge,
            displayMedium = base.displayMedium,
            displaySmall = base.displaySmall,
            headlineLarge = base.headlineLarge,
            headlineMedium = base.headlineMedium,
            headlineSmall = base.headlineSmall,
            titleLarge = androidx.compose.ui.text.TextStyle(
                fontSize = 20.sp,
                lineHeight = 25.sp,
                fontWeight = androidx.compose.ui.text.font.FontWeight.Bold,
                letterSpacing = (-0.2).sp,
            ),
            titleMedium = base.titleMedium.copy(
                fontSize = 16.sp,
                lineHeight = 21.sp,
                fontWeight = androidx.compose.ui.text.font.FontWeight.SemiBold,
            ),
            titleSmall = base.titleSmall,
            bodyLarge = androidx.compose.ui.text.TextStyle(
                fontSize = 16.sp,
                lineHeight = (16 * 1.55).sp,
                fontWeight = androidx.compose.ui.text.font.FontWeight.Normal,
            ),
            bodyMedium = base.bodyMedium.copy(fontSize = 14.sp, lineHeight = 20.sp),
            bodySmall = base.bodySmall.copy(fontSize = 14.sp, lineHeight = 19.sp),
            labelLarge = base.labelLarge,
            labelMedium = base.labelMedium.copy(
                fontSize = 12.sp,
                fontWeight = androidx.compose.ui.text.font.FontWeight.SemiBold,
            ),
            labelSmall = base.labelSmall.copy(fontSize = 12.sp, lineHeight = 15.sp),
        )
    }

// ---------------------------------------------------------------------------
// Theme
// ---------------------------------------------------------------------------

private const val ThemeTransitionMs = 300

/**
 * Dias app theme. Follows the system dark/light setting by default.
 *
 * Theme switching is animated: every color in the active scheme is wrapped
 * in [animateColorAsState] with a 400ms FastOutSlowIn tween, so toggling
 * dark/light (or a system change) cross-fades smoothly instead of flashing.
 * Usage is unchanged — just call `DiasTheme { ... }`.
 */
@Composable
fun DiasTheme(
    darkTheme: Boolean = isSystemInDarkTheme(),
    content: @Composable () -> Unit,
) {
    val target = if (darkTheme) DiasDarkColorScheme else DiasLightColorScheme

    // Animate the full color scheme on theme change.
    val primary by animateColorAsState(target.primary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "primary")
    val onPrimary by animateColorAsState(target.onPrimary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onPrimary")
    val primaryContainer by animateColorAsState(target.primaryContainer, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "primaryContainer")
    val onPrimaryContainer by animateColorAsState(target.onPrimaryContainer, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onPrimaryContainer")
    val secondary by animateColorAsState(target.secondary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "secondary")
    val onSecondary by animateColorAsState(target.onSecondary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onSecondary")
    val tertiary by animateColorAsState(target.tertiary, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "tertiary")
    val background by animateColorAsState(target.background, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "background")
    val onBackground by animateColorAsState(target.onBackground, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onBackground")
    val surface by animateColorAsState(target.surface, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surface")
    val onSurface by animateColorAsState(target.onSurface, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onSurface")
    val surfaceVariant by animateColorAsState(target.surfaceVariant, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceVariant")
    val onSurfaceVariant by animateColorAsState(target.onSurfaceVariant, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "onSurfaceVariant")
    val surfaceContainer by animateColorAsState(target.surfaceContainer, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceContainer")
    val surfaceContainerLow by animateColorAsState(target.surfaceContainerLow, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceContainerLow")
    val surfaceContainerHigh by animateColorAsState(target.surfaceContainerHigh, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "surfaceContainerHigh")
    val outline by animateColorAsState(target.outline, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "outline")
    val outlineVariant by animateColorAsState(target.outlineVariant, tween(ThemeTransitionMs, easing = FastOutSlowInEasing), label = "outlineVariant")

    val animatedScheme = if (darkTheme) {
        DiasDarkColorScheme.copy(
            primary = primary,
            onPrimary = onPrimary,
            primaryContainer = primaryContainer,
            onPrimaryContainer = onPrimaryContainer,
            secondary = secondary,
            onSecondary = onSecondary,
            tertiary = tertiary,
            background = background,
            onBackground = onBackground,
            surface = surface,
            onSurface = onSurface,
            surfaceVariant = surfaceVariant,
            onSurfaceVariant = onSurfaceVariant,
            surfaceContainer = surfaceContainer,
            surfaceContainerLow = surfaceContainerLow,
            surfaceContainerHigh = surfaceContainerHigh,
            outline = outline,
            outlineVariant = outlineVariant,
        )
    } else {
        DiasLightColorScheme.copy(
            primary = primary,
            onPrimary = onPrimary,
            primaryContainer = primaryContainer,
            onPrimaryContainer = onPrimaryContainer,
            secondary = secondary,
            onSecondary = onSecondary,
            tertiary = tertiary,
            background = background,
            onBackground = onBackground,
            surface = surface,
            onSurface = onSurface,
            surfaceVariant = surfaceVariant,
            onSurfaceVariant = onSurfaceVariant,
            surfaceContainer = surfaceContainer,
            surfaceContainerLow = surfaceContainerLow,
            surfaceContainerHigh = surfaceContainerHigh,
            outline = outline,
            outlineVariant = outlineVariant,
        )
    }

    MaterialTheme(
        colorScheme = animatedScheme,
        shapes = DiasShapes,
        typography = DiasTypography,
        content = content,
    )
}
