package com.nexorai.nexbot.ui

import android.graphics.Paint
import android.graphics.pdf.PdfDocument
import android.text.Layout
import android.text.StaticLayout
import android.text.TextPaint
import java.io.OutputStream

internal fun writeTranscriptPdf(text: String, output: OutputStream) {
    val paint = TextPaint(Paint.ANTI_ALIAS_FLAG).apply { textSize = 12f }
    val layout = StaticLayout.Builder.obtain(text, 0, text.length, paint, 515)
        .setAlignment(Layout.Alignment.ALIGN_NORMAL).setIncludePad(false).build()
    val pdf = PdfDocument()
    try {
        var line = 0
        var number = 1
        while (line < layout.lineCount) {
            val top = layout.getLineTop(line)
            do { line++ } while (line < layout.lineCount && layout.getLineBottom(line) - top <= 762)
            val page = pdf.startPage(PdfDocument.PageInfo.Builder(595, 842, number++).create())
            page.canvas.translate(40f, 40f)
            page.canvas.clipRect(0, 0, 515, layout.getLineBottom(line - 1) - top)
            page.canvas.translate(0f, -top.toFloat())
            layout.draw(page.canvas)
            pdf.finishPage(page)
        }
        pdf.writeTo(output)
    } finally {
        pdf.close()
    }
}
