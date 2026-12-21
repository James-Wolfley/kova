# Run in a fresh Windows PowerShell -NoProfile -STA process.
param([switch]$Interactive)
$ErrorActionPreference = 'Stop'
if (!$Interactive -or $env:OS -ne 'Windows_NT' -or
    [Threading.Thread]::CurrentThread.ApartmentState -ne 'STA') {
    throw 'Requires Windows, -STA and explicit -Interactive consent.'
}

Add-Type -AssemblyName System.Windows.Forms
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class KovaProbeDpi {
    [DllImport("user32.dll")]
    public static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    [DllImport("user32.dll")]
    public static extern uint GetDpiForWindow(IntPtr window);
}
'@

# Per-monitor v2. Never change process-wide DPI settings.
$previous = [KovaProbeDpi]::SetThreadDpiAwarenessContext([IntPtr](-4))
if ($previous -eq [IntPtr]::Zero) { throw 'Per-monitor DPI awareness unavailable.' }
$form = $null
try {
    $screen = [Windows.Forms.Screen]::FromPoint([Windows.Forms.Cursor]::Position)
    $form = [Windows.Forms.Form]::new()
    $form.Text = 'Kova click probe'
    $form.StartPosition = 'Manual'
    $form.FormBorderStyle = 'None'
    $form.AutoScaleMode = 'None'
    $form.Bounds = $screen.WorkingArea
    $form.BackColor = [Drawing.Color]::MidnightBlue
    $form.ForeColor = [Drawing.Color]::White
    $form.Font = [Drawing.Font]::new('Segoe UI', 14)
    $trial = @{ Down = 0; Up = 0; Lost = 0; Last = '-' }
    $form.add_Deactivate({
        $trial.Lost++
        $form.Invalidate()
    })
    $form.add_Activated({ $form.Invalidate() })
    $form.add_MouseDown({
        param($sender, $e)
        if ($e.Button -eq 'Left') {
            $trial.Down++
            $trial.Last = "$($e.X),$($e.Y)"
            $form.Invalidate()
        }
    })
    $form.add_MouseUp({
        param($sender, $e)
        if ($e.Button -eq 'Left') {
            $trial.Up++
            $form.Invalidate()
        }
    })
    $form.add_KeyDown({
        param($sender, $e)
        if ($e.KeyCode -eq 'Escape') { $form.Close() }
        if ($e.KeyData -eq 'Space') {
            $trial.Down = $trial.Up = $trial.Lost = 0
            $trial.Last = '-'
            $form.Invalidate()
        }
    })
    $form.add_Paint({
        param($sender, $e)
        $dpi = [KovaProbeDpi]::GetDpiForWindow($form.Handle)
        $text = @(
            "Kova click probe    $dpi DPI    $([Math]::Round(100 * $dpi / 96))%"
            "Left down $($trial.Down)    up $($trial.Up)    last client px $($trial.Last)"
            "Focus losses $($trial.Lost)    focused $($form.Focused)"
            'Space resets    Esc closes'
        ) -join "`n"
        [Windows.Forms.TextRenderer]::DrawText($e.Graphics, $text, $form.Font,
            $form.ClientRectangle, $form.ForeColor,
            [Windows.Forms.TextFormatFlags]'HorizontalCenter, VerticalCenter')
    })
    [void]$form.ShowDialog()
} finally {
    if ($form) { $form.Dispose() }
    [void][KovaProbeDpi]::SetThreadDpiAwarenessContext($previous)
}
