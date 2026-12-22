package com.nexorai.nexbot.ui

import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import java.util.UUID

private const val PASTED_TEXT_THRESHOLD = 200
private const val PASTED_TEXT_PREVIEW_LIMIT = 36

@Immutable
data class PastedTextCard(
    val id: String = UUID.randomUUID().toString(),
    val text: String,
)

fun detectInsertedLongPaste(old: String, new: String): String? {
    if (new.codePointCount(0, new.length) <= PASTED_TEXT_THRESHOLD) return null
    var prefix = 0
    while (prefix < old.length && prefix < new.length && old[prefix] == new[prefix]) prefix += 1
    var oldEnd = old.length
    var newEnd = new.length
    while (oldEnd > prefix && newEnd > prefix && old[oldEnd - 1] == new[newEnd - 1]) {
        oldEnd -= 1
        newEnd -= 1
    }
    val inserted = new.substring(prefix, newEnd)
    return inserted.takeIf { it.codePointCount(0, it.length) > PASTED_TEXT_THRESHOLD }
}

fun pastedTextPreview(text: String): String {
    val line = text.lineSequence().firstOrNull { it.isNotBlank() }?.trim().orEmpty()
    if (line.isEmpty()) return "粘贴文本"
    val points = line.codePointCount(0, line.length)
    if (points <= PASTED_TEXT_PREVIEW_LIMIT) return line
    val end = line.offsetByCodePoints(0, PASTED_TEXT_PREVIEW_LIMIT - 1)
    return line.substring(0, end) + "…"
}

@Composable
fun PastedTextCardStrip(
    cards: List<PastedTextCard>,
    disabled: Boolean,
    onPreview: (PastedTextCard) -> Unit,
    onRemove: (PastedTextCard) -> Unit,
) {
    if (cards.isEmpty()) return
    val scrollState = rememberScrollState()
    Row(
        modifier = Modifier.horizontalScroll(scrollState),
        horizontalArrangement = Arrangement.spacedBy(6.dp),
    ) {
        cards.forEach { card ->
            Surface(
                shape = RoundedCornerShape(16.dp),
                color = MaterialTheme.colorScheme.surface,
                border = BorderStroke(1.dp, MaterialTheme.colorScheme.outline),
                modifier = Modifier
                    .widthIn(min = 280.dp, max = 448.dp)
                    .width(340.dp)
                    .clickable(enabled = !disabled) { onPreview(card) },
            ) {
                Row(
                    modifier = Modifier.padding(start = 10.dp, end = 8.dp, top = 8.dp, bottom = 8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    DocumentGlyph(
                        size = 56.dp,
                        color = MaterialTheme.colorScheme.primary,
                        background = MaterialTheme.colorScheme.surfaceVariant,
                    )
                    Spacer(Modifier.width(12.dp))
                    Column(Modifier.weight(1f)) {
                        Text(
                            pastedTextPreview(card.text),
                            fontSize = 14.sp,
                            fontWeight = FontWeight.Medium,
                            color = MaterialTheme.colorScheme.onSurface,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis,
                        )
                        Text(
                            "粘贴文本",
                            modifier = Modifier.padding(top = 4.dp),
                            fontSize = 13.sp,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            maxLines = 1,
                        )
                    }
                    Text(
                        "×",
                        fontSize = 18.sp,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                        modifier = Modifier
                            .clip(RoundedCornerShape(8.dp))
                            .clickable(enabled = !disabled) { onRemove(card) }
                            .padding(horizontal = 8.dp, vertical = 6.dp),
                    )
                }
            }
        }
    }
}
