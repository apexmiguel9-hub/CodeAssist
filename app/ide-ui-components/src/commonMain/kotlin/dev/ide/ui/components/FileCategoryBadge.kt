package dev.ide.ui.components

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import dev.ide.ui.backend.FileCategory
import dev.ide.ui.theme.Ca
import dev.ide.ui.theme.FileCategoryColors
import dev.ide.ui.theme.Ide

/**
 * A file's category badge — a small tinted pill carrying the category id (`main`, `ui`, …) — shown
 * beside the name in the tabs, the file tree and the breadcrumb. [FileCategory.None] renders nothing:
 * the default category is the absence of one, and a grey pill on every uncategorised file is noise
 * (the new-file dialog still offers "None" explicitly).
 */
@Composable
fun CategoryBadge(category: FileCategory, modifier: Modifier = Modifier) {
    if (category == FileCategory.None) return
    val color = FileCategoryColors.of(category, Ide.colors.isDark)
    Box(
        modifier
            .background(color.copy(alpha = 0.16f), RoundedCornerShape(Ca.radius.pill))
            .padding(horizontal = 6.dp, vertical = 1.dp),
    ) {
        Text(
            category.id,
            color = color,
            style = MaterialTheme.typography.labelSmall,
            fontWeight = FontWeight.Medium,
        )
    }
}