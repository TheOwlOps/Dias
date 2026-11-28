package com.theowlops.boom.core.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

/**
 * Subset markdown renderer for bot replies (STUDY mobile-ux-redesign
 * §4.3, decision Q1: bot text is plain text + markdown, no bubble).
 * Mirrors the PWA renderer subset: headings, paragraphs, unordered /
 * ordered lists, fenced code blocks, inline `code`, **bold**, *italic*,
 * links, blockquotes, horizontal rules. Anything else renders as plain
 * text — bot output is never interpreted as anything richer.
 *
 * [streaming] appends the blinking block cursor used while tokens are
 * still arriving (the cursor is a plain glyph here; the PWA animates
 * the same affordance via CSS).
 */
@Composable
fun MarkdownText(
    text: String,
    modifier: Modifier = Modifier,
    streaming: Boolean = false,
) {
    val blocks = remember(text) { parseMarkdownBlocks(text) }
    val bodyStyle = MaterialTheme.typography.bodyLarge
    val ink = MaterialTheme.colorScheme.onSurface
    Column(modifier = modifier) {
        blocks.forEachIndexed { index, block ->
            if (index > 0) Spacer(Modifier.height(10.dp))
            when (block) {
                is MdBlock.Heading -> Text(
                    text = inlineMarkdown(block.text),
                    style = bodyStyle.copy(
                        fontSize = when (block.level) {
                            1 -> 20.sp
                            2 -> 18.sp
                            else -> 17.sp
                        },
                        lineHeight = 24.sp,
                        fontWeight = FontWeight.SemiBold,
                    ),
                    color = ink,
                )
                is MdBlock.Paragraph -> Text(
                    text = inlineMarkdown(block.text),
                    style = bodyStyle,
                    color = ink,
                )
                is MdBlock.Bullets -> Column {
                    block.items.forEach { item ->
                        Row {
                            Text(
                                text = block.marker,
                                style = bodyStyle,
                                color = ink,
                                modifier = Modifier.padding(end = 8.dp),
                            )
                            Text(
                                text = inlineMarkdown(item),
                                style = bodyStyle,
                                color = ink,
                            )
                        }
                    }
                }
                is MdBlock.Code -> Text(
                    text = block.text,
                    style = bodyStyle.copy(
                        fontFamily = FontFamily.Monospace,
                        fontSize = 13.sp,
                        lineHeight = 19.sp,
                    ),
                    color = ink,
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .background(MaterialTheme.colorScheme.surface)
                        .border(
                            1.dp,
                            MaterialTheme.colorScheme.outlineVariant,
                            RoundedCornerShape(12.dp),
                        )
                        .horizontalScroll(rememberScrollState())
                        .padding(12.dp),
                )
                is MdBlock.Quote -> Text(
                    text = inlineMarkdown(block.text),
                    style = bodyStyle,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    modifier = Modifier
                        .padding(start = 12.dp),
                )
                MdBlock.Rule -> Spacer(
                    Modifier
                        .fillMaxWidth()
                        .height(1.dp)
                        .background(MaterialTheme.colorScheme.outlineVariant),
                )
            }
        }
        if (streaming) {
            Text(
                text = "▍",
                style = bodyStyle,
                color = ink,
            )
        }
    }
}

/** Block model for [parseMarkdownBlocks]; kept internal-simple. */
sealed interface MdBlock {
    data class Heading(val level: Int, val text: String) : MdBlock
    data class Paragraph(val text: String) : MdBlock
    data class Bullets(val items: List<String>, val marker: String) : MdBlock
    data class Code(val text: String) : MdBlock
    data class Quote(val text: String) : MdBlock
    data object Rule : MdBlock
}

/**
 * Line-based block parser. An unclosed fence (mid-stream text) is
 * treated as closed at end of input, matching the PWA renderer.
 */
fun parseMarkdownBlocks(src: String): List<MdBlock> {
    val out = mutableListOf<MdBlock>()
    val lines = src.split("\n")
    var i = 0
    val para = StringBuilder()
    fun flushPara() {
        if (para.isNotEmpty()) {
            out.add(MdBlock.Paragraph(para.toString().trim()))
            para.setLength(0)
        }
    }
    while (i < lines.size) {
        val line = lines[i]
        when {
            line.startsWith("```") -> {
                flushPara()
                val buf = StringBuilder()
                i++
                while (i < lines.size && !lines[i].startsWith("```")) {
                    if (buf.isNotEmpty()) buf.append("\n")
                    buf.append(lines[i])
                    i++
                }
                i++
                out.add(MdBlock.Code(buf.toString()))
            }
            line.matches(Regex("#{1,3}\\s+.*")) -> {
                flushPara()
                val level = line.takeWhile { it == '#' }.length
                out.add(MdBlock.Heading(level, line.drop(level).trim()))
                i++
            }
            line.trim().matches(Regex("-{3,}|\\*{3,}")) -> {
                flushPara()
                out.add(MdBlock.Rule)
                i++
            }
            line.trimStart().matches(Regex("[-*+]\\s+.*")) ||
                line.trimStart().matches(Regex("\\d+[.)]\\s+.*")) -> {
                flushPara()
                val ordered = line.trimStart().first().isDigit()
                val items = mutableListOf<String>()
                var n = 1
                while (i < lines.size &&
                    (lines[i].trimStart().matches(Regex("[-*+]\\s+.*")) ||
                        lines[i].trimStart().matches(Regex("\\d+[.)]\\s+.*")))
                ) {
                    val raw = lines[i].trimStart()
                    items.add(raw.replace(Regex("^([-*+]|\\d+[.)])\\s+"), ""))
                    i++
                    n++
                }
                out.add(MdBlock.Bullets(items, if (ordered) "•" else "•"))
            }
            line.startsWith("> ") || line == ">" -> {
                flushPara()
                out.add(MdBlock.Quote(line.removePrefix(">").trim()))
                i++
            }
            line.isBlank() -> {
                flushPara()
                i++
            }
            else -> {
                if (para.isNotEmpty()) para.append(" ")
                para.append(line.trim())
                i++
            }
        }
    }
    flushPara()
    return out
}

/** Inline spans: `code`, **bold**, *italic*, [label](url) as underline. */
fun inlineMarkdown(src: String): AnnotatedString {
    val codeStyle = SpanStyle(
        fontFamily = FontFamily.Monospace,
        fontSize = 13.5.sp,
        background = Color(0xFF1A1A1A),
    )
    return buildAnnotatedString {
        var i = 0
        while (i < src.length) {
            when {
                src.startsWith("**", i) -> {
                    val end = src.indexOf("**", i + 2)
                    if (end > i) {
                        withStyle(SpanStyle(fontWeight = FontWeight.Bold)) {
                            append(src.substring(i + 2, end))
                        }
                        i = end + 2
                    } else {
                        append(src[i]); i++
                    }
                }
                src[i] == '`' -> {
                    val end = src.indexOf('`', i + 1)
                    if (end > i) {
                        withStyle(codeStyle) { append(src.substring(i + 1, end)) }
                        i = end + 1
                    } else {
                        append(src[i]); i++
                    }
                }
                src[i] == '*' && !src.startsWith("**", i) -> {
                    val end = src.indexOf('*', i + 1)
                    if (end > i) {
                        withStyle(SpanStyle(fontStyle = FontStyle.Italic)) {
                            append(src.substring(i + 1, end))
                        }
                        i = end + 1
                    } else {
                        append(src[i]); i++
                    }
                }
                src[i] == '[' -> {
                    val close = src.indexOf("](", i)
                    val end = if (close > i) src.indexOf(')', close) else -1
                    if (close > i && end > close) {
                        withStyle(SpanStyle(textDecoration = TextDecoration.Underline)) {
                            append(src.substring(i + 1, close))
                        }
                        i = end + 1
                    } else {
                        append(src[i]); i++
                    }
                }
                else -> {
                    append(src[i]); i++
                }
            }
        }
    }
}
