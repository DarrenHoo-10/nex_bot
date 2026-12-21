// NexBot Windows native keep-awake, wake, network, power-source and lock-state helper.
// Compiled at build time with pinned .NET Framework 4.x csc.exe (strict C# 5 syntax).
// Speaks newline-delimited JSON on stdin/stdout (using raw UTF-8 streams, never Console.*Encoding):
//   stdout -> Node: ready, lock, wake, sleep, power, network, keep_awake, session_switch, pong
//   stdin  <- Node: { "op": "set_keep_awake", "enabled": bool, "reason": string }
//                   { "op": "ping", "id": string }
//                   { "op": "quit" }
//
// Invariants:
// - Hidden top-level tool window (NOT HWND_MESSAGE) + RegisterPowerSettingNotification + RegisterSuspendResumeNotification
//   so WM_POWERBROADCAST and power/battery changes are reliably received (S1.09).
// - Uses ONLY PowerRequestSystemRequired (never PowerRequestDisplayRequired so the screen turns off normally).
// - Fails closed to lockState="unknown" whenever WTSRegisterSessionNotification is not registered or WTSQuerySessionInformation
//   cannot prove an active unlocked session; retries WTS registration periodically until active (S1.01).
// - Retains _powerRequest handle & active flag on PowerClearRequest failure so caller retries/restarts (S1.12).
// - Uses raw UTF-8 StreamReader/StreamWriter on StandardInput/StandardOutput so winexe works without a console (S1.21).

using System;
using System.Collections.Generic;
using System.IO;
using System.Net.NetworkInformation;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;
using System.Web.Script.Serialization;
using System.Windows.Forms;

namespace NexBot.WinHelper
{
    internal static class NativeMethods
    {
        public static readonly IntPtr WTS_CURRENT_SERVER_HANDLE = IntPtr.Zero;
        public const int WTS_CURRENT_SESSION = -1;
        public const int NOTIFY_FOR_THIS_SESSION = 0;

        public const int WS_POPUP = unchecked((int)0x80000000);
        public const int WS_EX_TOOLWINDOW = 0x00000080;
        public const int WS_EX_NOACTIVATE = 0x08000000;

        public const int WM_TIMER = 0x0113;
        public const int WM_POWERBROADCAST = 0x0218;
        public const int WM_WTSSESSION_CHANGE = 0x02B1;
        public const int WM_USER_COMMAND = 0x0400 + 42;
        public const int WM_USER_NETWORK = 0x0400 + 43;

        public const int PBT_APMSUSPEND = 0x0004;
        public const int PBT_APMRESUMESUSPEND = 0x0007;
        public const int PBT_APMPOWERSTATUSCHANGE = 0x000A;
        public const int PBT_APMRESUMEAUTOMATIC = 0x0012;
        public const int PBT_POWERSETTINGCHANGE = 0x8013;

        public const int WTS_CONSOLE_CONNECT = 0x1;
        public const int WTS_CONSOLE_DISCONNECT = 0x2;
        public const int WTS_REMOTE_CONNECT = 0x3;
        public const int WTS_REMOTE_DISCONNECT = 0x4;
        public const int WTS_SESSION_LOCK = 0x7;
        public const int WTS_SESSION_UNLOCK = 0x8;

        public const int WTS_SESSION_INFO_EX = 25;
        public const int WTS_ACTIVE_STATE = 0;
        public const int WTS_SESSIONSTATE_LOCK = 0;
        public const int WTS_SESSIONSTATE_UNLOCK = 1;

        public const int DEVICE_NOTIFY_WINDOW_HANDLE = 0x00000000;

        public const uint POWER_REQUEST_CONTEXT_VERSION = 0;
        public const uint POWER_REQUEST_CONTEXT_SIMPLE_STRING = 1;
        // PowerRequestDisplayRequired = 0 (FORBIDDEN), PowerRequestSystemRequired = 1.
        public const int POWER_REQUEST_SYSTEM_REQUIRED = 1;

        public static readonly Guid GUID_ACDC_POWER_SOURCE = new Guid("5D3E9A59-E9D5-4B00-A6BD-FF34FF516548");
        public static readonly Guid GUID_BATTERY_PERCENTAGE_REMAINING = new Guid("A7AD8041-B45A-4CAE-87A3-EECBB468A9E1");

        [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
        public struct REASON_CONTEXT
        {
            public uint Version;
            public uint Flags;
            [MarshalAs(UnmanagedType.LPWStr)]
            public string SimpleReasonString;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct SYSTEM_POWER_STATUS
        {
            public byte ACLineStatus;
            public byte BatteryFlag;
            public byte BatteryLifePercent;
            public byte SystemStatusFlag;
            public uint BatteryLifeTime;
            public uint BatteryFullLifeTime;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct WTSINFOEX_LEVEL1_HEADER
        {
            public uint SessionId;
            public int SessionState;
            public int SessionFlags;
            // Anchor enforces 8-byte natural alignment matching WTSINFOEX_LEVEL1_W (which contains LARGE_INTEGER LogonTime)
            // without requiring non-blittable ByValTStr marshaling for Marshal.OffsetOf.
            public long AlignmentAnchor;
        }

        [StructLayout(LayoutKind.Sequential)]
        public struct WTSINFOEXW_HEADER
        {
            public uint Level;
            public WTSINFOEX_LEVEL1_HEADER Level1;
        }

        [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        public static extern IntPtr PowerCreateRequest(ref REASON_CONTEXT context);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool PowerSetRequest(IntPtr powerRequest, int requestType);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool PowerClearRequest(IntPtr powerRequest, int requestType);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool CloseHandle(IntPtr handle);

        [DllImport("kernel32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool GetSystemPowerStatus(out SYSTEM_POWER_STATUS status);

        [DllImport("wtsapi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool WTSRegisterSessionNotification(IntPtr hWnd, int dwFlags);

        [DllImport("wtsapi32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool WTSUnRegisterSessionNotification(IntPtr hWnd);

        [DllImport("wtsapi32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool WTSQuerySessionInformation(
            IntPtr hServer,
            int sessionId,
            int wtsInfoClass,
            out IntPtr ppBuffer,
            out uint pBytesReturned);

        [DllImport("wtsapi32.dll")]
        public static extern void WTSFreeMemory(IntPtr memory);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern IntPtr RegisterPowerSettingNotification(IntPtr hRecipient, ref Guid powerSettingGuid, int flags);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool UnregisterPowerSettingNotification(IntPtr handle);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern IntPtr RegisterSuspendResumeNotification(IntPtr hRecipient, int flags);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool UnregisterSuspendResumeNotification(IntPtr handle);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool PostMessage(IntPtr hWnd, int msg, IntPtr wParam, IntPtr lParam);

        [DllImport("user32.dll", SetLastError = true)]
        public static extern IntPtr SetTimer(IntPtr hWnd, IntPtr nIDEvent, uint uElapse, IntPtr lpTimerFunc);

        [DllImport("user32.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        public static extern bool KillTimer(IntPtr hWnd, IntPtr uIDEvent);
    }

    internal sealed class PowerSnapshot
    {
        public string PowerSource;
        public bool LowBattery;
        public int? BatteryPercent;
    }

    internal sealed class InboundCommand
    {
        public string Op;
        public bool Enabled;
        public string Reason;
        public string Id;
    }

    internal sealed class HelperMessageWindow : NativeWindow, IDisposable
    {
        private static readonly IntPtr TIMER_WTS_RETRY = new IntPtr(1);
        private const uint WTS_RETRY_MS = 5000;

        private readonly object _stdoutLock = new object();
        private readonly object _queueLock = new object();
        private readonly Queue<InboundCommand> _commands = new Queue<InboundCommand>();
        private readonly JavaScriptSerializer _serializer = new JavaScriptSerializer();
        private readonly StreamWriter _stdout;

        private IntPtr _hwnd = IntPtr.Zero;
        private IntPtr _powerRequest = IntPtr.Zero;
        private IntPtr _acdcPowerNotify = IntPtr.Zero;
        private IntPtr _batteryPctNotify = IntPtr.Zero;
        private IntPtr _suspendResumeNotify = IntPtr.Zero;
        private bool _keepAwakeActive;
        private bool _wtsRegistered;
        private bool _wtsRetryTimerActive;
        private bool _networkSubscribed;
        private bool _disposed;

        public HelperMessageWindow(StreamWriter stdout)
        {
            _stdout = stdout;
            // Hidden top-level tool window (NEVER HWND_MESSAGE) so Win32 delivers WM_POWERBROADCAST broadcasts (S1.09).
            CreateParams cp = new CreateParams();
            cp.Caption = "NexBotWinHelperWindow";
            cp.Style = NativeMethods.WS_POPUP;
            cp.ExStyle = NativeMethods.WS_EX_TOOLWINDOW | NativeMethods.WS_EX_NOACTIVATE;
            cp.X = 0;
            cp.Y = 0;
            cp.Width = 0;
            cp.Height = 0;
            CreateHandle(cp);
            lock (_queueLock)
            {
                _hwnd = Handle;
            }

            TryRegisterWts();
            if (!_wtsRegistered)
            {
                StartWtsRetryTimer();
            }

            RegisterPowerNotifications();
            SubscribeNetworkEvents();

            NativeMethods.REASON_CONTEXT ctx = new NativeMethods.REASON_CONTEXT();
            ctx.Version = NativeMethods.POWER_REQUEST_CONTEXT_VERSION;
            ctx.Flags = NativeMethods.POWER_REQUEST_CONTEXT_SIMPLE_STRING;
            ctx.SimpleReasonString = "NexBot background device and CLI agent execution";
            IntPtr req = NativeMethods.PowerCreateRequest(ref ctx);
            if (req != IntPtr.Zero && req != new IntPtr(-1))
            {
                _powerRequest = req;
            }
        }

        private void TryRegisterWts()
        {
            if (_wtsRegistered || Handle == IntPtr.Zero)
            {
                return;
            }
            _wtsRegistered = NativeMethods.WTSRegisterSessionNotification(Handle, NativeMethods.NOTIFY_FOR_THIS_SESSION);
            if (_wtsRegistered && _wtsRetryTimerActive)
            {
                NativeMethods.KillTimer(Handle, TIMER_WTS_RETRY);
                _wtsRetryTimerActive = false;
            }
        }

        private void StartWtsRetryTimer()
        {
            if (_wtsRetryTimerActive || Handle == IntPtr.Zero)
            {
                return;
            }
            if (NativeMethods.SetTimer(Handle, TIMER_WTS_RETRY, WTS_RETRY_MS, IntPtr.Zero) != IntPtr.Zero)
            {
                _wtsRetryTimerActive = true;
            }
        }

        private void RegisterPowerNotifications()
        {
            if (Handle == IntPtr.Zero)
            {
                return;
            }
            Guid acdcGuid = NativeMethods.GUID_ACDC_POWER_SOURCE;
            _acdcPowerNotify = NativeMethods.RegisterPowerSettingNotification(Handle, ref acdcGuid, NativeMethods.DEVICE_NOTIFY_WINDOW_HANDLE);
            Guid pctGuid = NativeMethods.GUID_BATTERY_PERCENTAGE_REMAINING;
            _batteryPctNotify = NativeMethods.RegisterPowerSettingNotification(Handle, ref pctGuid, NativeMethods.DEVICE_NOTIFY_WINDOW_HANDLE);
            try
            {
                _suspendResumeNotify = NativeMethods.RegisterSuspendResumeNotification(Handle, NativeMethods.DEVICE_NOTIFY_WINDOW_HANDLE);
            }
            catch (EntryPointNotFoundException)
            {
                _suspendResumeNotify = IntPtr.Zero;
            }
        }

        private void SubscribeNetworkEvents()
        {
            try
            {
                NetworkChange.NetworkAvailabilityChanged += OnNetworkAvailabilityChanged;
                NetworkChange.NetworkAddressChanged += OnNetworkAddressChanged;
                _networkSubscribed = true;
            }
            catch
            {
                _networkSubscribed = false;
            }
        }

        private void OnNetworkAvailabilityChanged(object sender, NetworkAvailabilityEventArgs e)
        {
            PostNetworkEvent(e != null && e.IsAvailable ? 1 : 0, 1);
        }

        private void OnNetworkAddressChanged(object sender, EventArgs e)
        {
            bool available = false;
            try
            {
                available = NetworkInterface.GetIsNetworkAvailable();
            }
            catch
            {
                available = false;
            }
            PostNetworkEvent(available ? 1 : 0, 2);
        }

        private void PostNetworkEvent(int onlineFlag, int reasonCode)
        {
            IntPtr target;
            lock (_queueLock)
            {
                target = _hwnd;
            }
            if (target != IntPtr.Zero)
            {
                NativeMethods.PostMessage(target, NativeMethods.WM_USER_NETWORK, new IntPtr(onlineFlag), new IntPtr(reasonCode));
            }
        }

        public void EmitReady()
        {
            PowerSnapshot power = ReadPowerStatus();
            string lockState = QueryVerifiedLockState();
            Dictionary<string, object> payload = new Dictionary<string, object>();
            payload["type"] = "ready";
            payload["platform"] = "win32";
            payload["lockState"] = lockState;
            payload["wtsRegistered"] = _wtsRegistered;
            payload["powerSource"] = power.PowerSource;
            payload["lowBattery"] = power.LowBattery;
            payload["batteryPercent"] = power.BatteryPercent;
            Emit(payload);
        }

        public void EnqueueCommand(InboundCommand cmd)
        {
            IntPtr target;
            lock (_queueLock)
            {
                _commands.Enqueue(cmd);
                target = _hwnd;
            }
            if (target != IntPtr.Zero)
            {
                NativeMethods.PostMessage(target, NativeMethods.WM_USER_COMMAND, IntPtr.Zero, IntPtr.Zero);
            }
        }

        protected override void WndProc(ref Message m)
        {
            if (m.Msg == NativeMethods.WM_USER_COMMAND)
            {
                DrainCommands();
                return;
            }
            if (m.Msg == NativeMethods.WM_USER_NETWORK)
            {
                bool online = m.WParam.ToInt32() != 0;
                string reason = m.LParam.ToInt32() == 1 ? "availability_changed" : "address_changed";
                Dictionary<string, object> payload = new Dictionary<string, object>();
                payload["type"] = "network";
                payload["online"] = online;
                payload["reason"] = reason;
                Emit(payload);
                return;
            }
            if (m.Msg == NativeMethods.WM_TIMER && m.WParam == TIMER_WTS_RETRY)
            {
                TryRegisterWts();
                if (_wtsRegistered)
                {
                    EmitLock(QueryVerifiedLockState(), "wts_registered_retry");
                }
                else
                {
                    EmitLock("unknown", "wts_unregistered");
                }
                return;
            }
            if (m.Msg == NativeMethods.WM_POWERBROADCAST)
            {
                int evt = m.WParam.ToInt32();
                if (evt == NativeMethods.PBT_APMRESUMEAUTOMATIC)
                {
                    EmitLock("unknown", "resume_automatic_invalidate");
                    EmitSimple("wake", "reason", "resume_automatic");
                    HandlePowerStatusChange();
                    EmitLock(QueryVerifiedLockState(), "resume_automatic_verify");
                }
                else if (evt == NativeMethods.PBT_APMRESUMESUSPEND)
                {
                    EmitLock("unknown", "resume_suspend_invalidate");
                    EmitSimple("wake", "reason", "resume_suspend");
                    HandlePowerStatusChange();
                    EmitLock(QueryVerifiedLockState(), "resume_suspend_verify");
                }
                else if (evt == NativeMethods.PBT_APMSUSPEND)
                {
                    // Invalidate pre-sleep unlocked state so resume must re-verify (S1.01).
                    EmitLock("unknown", "suspend");
                    EmitSimple("sleep", "reason", "suspend");
                }
                else if (evt == NativeMethods.PBT_APMPOWERSTATUSCHANGE || evt == NativeMethods.PBT_POWERSETTINGCHANGE)
                {
                    HandlePowerStatusChange();
                }
            }
            else if (m.Msg == NativeMethods.WM_WTSSESSION_CHANGE)
            {
                int evt = m.WParam.ToInt32();
                if (evt == NativeMethods.WTS_SESSION_LOCK)
                {
                    EmitLock("locked", "wts_session_lock");
                }
                else if (evt == NativeMethods.WTS_SESSION_UNLOCK)
                {
                    EmitLock(QueryVerifiedLockState(), "wts_session_unlock");
                }
                else if (evt == NativeMethods.WTS_CONSOLE_DISCONNECT)
                {
                    EmitSimple("session_switch", "reason", "wts_console_disconnect");
                }
                else if (evt == NativeMethods.WTS_REMOTE_DISCONNECT)
                {
                    EmitSimple("session_switch", "reason", "wts_remote_disconnect");
                }
                else if (evt == NativeMethods.WTS_CONSOLE_CONNECT || evt == NativeMethods.WTS_REMOTE_CONNECT)
                {
                    EmitLock("unknown", "wts_connect_invalidate");
                    EmitLock(QueryVerifiedLockState(), evt == NativeMethods.WTS_CONSOLE_CONNECT ? "wts_console_connect" : "wts_remote_connect");
                }
            }
            base.WndProc(ref m);
        }

        private void DrainCommands()
        {
            while (true)
            {
                InboundCommand cmd = null;
                lock (_queueLock)
                {
                    if (_commands.Count > 0)
                    {
                        cmd = _commands.Dequeue();
                    }
                }
                if (cmd == null)
                {
                    break;
                }
                if (cmd.Op == "quit")
                {
                    SetKeepAwake(false, "quit", null);
                    Application.ExitThread();
                    return;
                }
                if (cmd.Op == "ping")
                {
                    Dictionary<string, object> pong = new Dictionary<string, object>();
                    pong["type"] = "pong";
                    if (!string.IsNullOrEmpty(cmd.Id))
                    {
                        pong["id"] = cmd.Id;
                    }
                    Emit(pong);
                }
                else if (cmd.Op == "set_keep_awake")
                {
                    SetKeepAwake(cmd.Enabled, cmd.Reason ?? "", cmd.Id);
                }
            }
        }

        private void HandlePowerStatusChange()
        {
            PowerSnapshot power = ReadPowerStatus();
            Dictionary<string, object> payload = new Dictionary<string, object>();
            payload["type"] = "power";
            payload["powerSource"] = power.PowerSource;
            payload["lowBattery"] = power.LowBattery;
            payload["batteryPercent"] = power.BatteryPercent;
            Emit(payload);
            // Defensive low-battery release inside the helper itself.
            if (power.LowBattery && _keepAwakeActive)
            {
                SetKeepAwake(false, "low_battery", null);
            }
        }

        private void SetKeepAwake(bool enabled, string reason, string commandId)
        {
            if (enabled)
            {
                PowerSnapshot power = ReadPowerStatus();
                if (power.LowBattery)
                {
                    enabled = false;
                    reason = "low_battery";
                }
            }
            string error = null;
            if (_powerRequest == IntPtr.Zero)
            {
                _keepAwakeActive = false;
                if (enabled)
                {
                    error = "PowerCreateRequest unavailable";
                }
            }
            else if (enabled && !_keepAwakeActive)
            {
                if (NativeMethods.PowerSetRequest(_powerRequest, NativeMethods.POWER_REQUEST_SYSTEM_REQUIRED))
                {
                    _keepAwakeActive = true;
                }
                else
                {
                    error = "PowerSetRequest failed: " + Marshal.GetLastWin32Error();
                }
            }
            else if (!enabled && _keepAwakeActive)
            {
                if (NativeMethods.PowerClearRequest(_powerRequest, NativeMethods.POWER_REQUEST_SYSTEM_REQUIRED))
                {
                    _keepAwakeActive = false;
                }
                else
                {
                    // Retain _keepAwakeActive=true and handle so supervisor knows release failed and retries/restarts (S1.12).
                    error = "PowerClearRequest failed: " + Marshal.GetLastWin32Error();
                }
            }
            Dictionary<string, object> reply = new Dictionary<string, object>();
            reply["type"] = "keep_awake";
            reply["active"] = _keepAwakeActive;
            reply["reason"] = reason;
            if (!string.IsNullOrEmpty(commandId))
            {
                reply["id"] = commandId;
            }
            if (!string.IsNullOrEmpty(error))
            {
                reply["error"] = error;
            }
            Emit(reply);
        }

        private static PowerSnapshot ReadPowerStatus()
        {
            PowerSnapshot snap = new PowerSnapshot();
            snap.PowerSource = "unknown";
            snap.LowBattery = false;
            snap.BatteryPercent = null;
            NativeMethods.SYSTEM_POWER_STATUS status;
            if (!NativeMethods.GetSystemPowerStatus(out status))
            {
                return snap;
            }
            if (status.ACLineStatus == 1)
            {
                snap.PowerSource = "ac";
            }
            else if (status.ACLineStatus == 0)
            {
                snap.PowerSource = "dc";
            }
            bool noBattery = (status.BatteryFlag & 128) != 0 || status.BatteryFlag == 255;
            if (!noBattery && status.BatteryLifePercent <= 100)
            {
                snap.BatteryPercent = (int)status.BatteryLifePercent;
            }
            if (snap.PowerSource == "dc" && !noBattery)
            {
                bool flagLowOrCritical = (status.BatteryFlag & 0x06) != 0;
                bool pctLow = snap.BatteryPercent.HasValue && snap.BatteryPercent.Value <= 20;
                snap.LowBattery = flagLowOrCritical || pctLow;
            }
            return snap;
        }

        /// <summary>
        /// Fails closed to "unknown" unless WTS session notifications are registered AND WTSQuerySessionInformation
        /// proves the current session is active and explicitly unlocked (S1.01).
        /// </summary>
        private string QueryVerifiedLockState()
        {
            if (!_wtsRegistered)
            {
                StartWtsRetryTimer();
                return "unknown";
            }
            // Requires Windows 8+ (version >= 6.2) for standardized WTS_SESSIONSTATE_LOCK/UNLOCK values.
            if (Environment.OSVersion.Version < new Version(6, 2))
            {
                return "unknown";
            }
            IntPtr buffer = IntPtr.Zero;
            uint bytesReturned = 0;
            try
            {
                bool ok = NativeMethods.WTSQuerySessionInformation(
                    NativeMethods.WTS_CURRENT_SERVER_HANDLE,
                    NativeMethods.WTS_CURRENT_SESSION,
                    NativeMethods.WTS_SESSION_INFO_EX,
                    out buffer,
                    out bytesReturned);
                int levelOffset = Marshal.OffsetOf(typeof(NativeMethods.WTSINFOEXW_HEADER), "Level").ToInt32();
                int level1Offset = Marshal.OffsetOf(typeof(NativeMethods.WTSINFOEXW_HEADER), "Level1").ToInt32();
                int stateOffset = level1Offset + Marshal.OffsetOf(typeof(NativeMethods.WTSINFOEX_LEVEL1_HEADER), "SessionState").ToInt32();
                int flagsOffset = level1Offset + Marshal.OffsetOf(typeof(NativeMethods.WTSINFOEX_LEVEL1_HEADER), "SessionFlags").ToInt32();
                if (!ok || buffer == IntPtr.Zero || bytesReturned < (uint)(flagsOffset + 4))
                {
                    return "unknown";
                }
                int level = Marshal.ReadInt32(buffer, levelOffset);
                if (level != 1)
                {
                    return "unknown";
                }
                int sessionState = Marshal.ReadInt32(buffer, stateOffset);
                int sessionFlags = Marshal.ReadInt32(buffer, flagsOffset);
                if (sessionFlags == NativeMethods.WTS_SESSIONSTATE_LOCK)
                {
                    return "locked";
                }
                if (sessionState != NativeMethods.WTS_ACTIVE_STATE)
                {
                    return "unknown";
                }
                if (sessionFlags == NativeMethods.WTS_SESSIONSTATE_UNLOCK)
                {
                    return "unlocked";
                }
                return "unknown";
            }
            catch
            {
                return "unknown";
            }
            finally
            {
                if (buffer != IntPtr.Zero)
                {
                    NativeMethods.WTSFreeMemory(buffer);
                }
            }
        }

        private void EmitLock(string state, string reason)
        {
            Dictionary<string, object> payload = new Dictionary<string, object>();
            payload["type"] = "lock";
            payload["state"] = state;
            payload["reason"] = reason;
            payload["wtsRegistered"] = _wtsRegistered;
            Emit(payload);
        }

        private void EmitSimple(string type, string key, string value)
        {
            Dictionary<string, object> payload = new Dictionary<string, object>();
            payload["type"] = type;
            payload[key] = value;
            Emit(payload);
        }

        private void Emit(Dictionary<string, object> payload)
        {
            string line = _serializer.Serialize(payload);
            lock (_stdoutLock)
            {
                try
                {
                    _stdout.WriteLine(line);
                    _stdout.Flush();
                }
                catch
                {
                    // Parent pipe closed; exit cleanly on next command/EOF.
                }
            }
        }

        public void Dispose()
        {
            if (_disposed)
            {
                return;
            }
            _disposed = true;
            if (_networkSubscribed)
            {
                try { NetworkChange.NetworkAvailabilityChanged -= OnNetworkAvailabilityChanged; } catch { }
                try { NetworkChange.NetworkAddressChanged -= OnNetworkAddressChanged; } catch { }
                _networkSubscribed = false;
            }
            if (_acdcPowerNotify != IntPtr.Zero)
            {
                NativeMethods.UnregisterPowerSettingNotification(_acdcPowerNotify);
                _acdcPowerNotify = IntPtr.Zero;
            }
            if (_batteryPctNotify != IntPtr.Zero)
            {
                NativeMethods.UnregisterPowerSettingNotification(_batteryPctNotify);
                _batteryPctNotify = IntPtr.Zero;
            }
            if (_suspendResumeNotify != IntPtr.Zero)
            {
                try { NativeMethods.UnregisterSuspendResumeNotification(_suspendResumeNotify); } catch { }
                _suspendResumeNotify = IntPtr.Zero;
            }
            if (_powerRequest != IntPtr.Zero)
            {
                if (_keepAwakeActive)
                {
                    NativeMethods.PowerClearRequest(_powerRequest, NativeMethods.POWER_REQUEST_SYSTEM_REQUIRED);
                    _keepAwakeActive = false;
                }
                NativeMethods.CloseHandle(_powerRequest);
                _powerRequest = IntPtr.Zero;
            }
            lock (_queueLock)
            {
                _hwnd = IntPtr.Zero;
            }
            if (_wtsRetryTimerActive && Handle != IntPtr.Zero)
            {
                NativeMethods.KillTimer(Handle, TIMER_WTS_RETRY);
                _wtsRetryTimerActive = false;
            }
            if (_wtsRegistered && Handle != IntPtr.Zero)
            {
                NativeMethods.WTSUnRegisterSessionNotification(Handle);
                _wtsRegistered = false;
            }
            if (Handle != IntPtr.Zero)
            {
                DestroyHandle();
            }
        }
    }

    internal static class Program
    {
        [STAThread]
        private static int Main()
        {
            // Use explicit UTF-8 streams on standard handles rather than Console.InputEncoding/OutputEncoding,
            // which call SetConsoleCP/SetConsoleOutputCP and throw in a console-less winexe process (S1.21).
            UTF8Encoding utf8NoBom = new UTF8Encoding(false);
            using (StreamReader stdinReader = new StreamReader(Console.OpenStandardInput(), utf8NoBom, false, 4096, true))
            using (StreamWriter stdoutWriter = new StreamWriter(Console.OpenStandardOutput(), utf8NoBom, 4096, true))
            using (HelperMessageWindow window = new HelperMessageWindow(stdoutWriter))
            {
                stdoutWriter.AutoFlush = true;
                window.EmitReady();

                Thread reader = new Thread(delegate()
                {
                    JavaScriptSerializer parser = new JavaScriptSerializer();
                    try
                    {
                        string line;
                        while ((line = stdinReader.ReadLine()) != null)
                        {
                            string trimmed = line.Trim();
                            if (trimmed.Length == 0)
                            {
                                continue;
                            }
                            try
                            {
                                Dictionary<string, object> raw = parser.Deserialize<Dictionary<string, object>>(trimmed);
                                if (raw == null)
                                {
                                    continue;
                                }
                                object opObj;
                                if (!raw.TryGetValue("op", out opObj) || !(opObj is string))
                                {
                                    continue;
                                }
                                InboundCommand cmd = new InboundCommand();
                                cmd.Op = (string)opObj;
                                object enabledObj;
                                if (raw.TryGetValue("enabled", out enabledObj) && enabledObj is bool)
                                {
                                    cmd.Enabled = (bool)enabledObj;
                                }
                                object reasonObj;
                                if (raw.TryGetValue("reason", out reasonObj) && reasonObj is string)
                                {
                                    cmd.Reason = (string)reasonObj;
                                }
                                object idObj;
                                if (raw.TryGetValue("id", out idObj) && idObj is string)
                                {
                                    cmd.Id = (string)idObj;
                                }
                                window.EnqueueCommand(cmd);
                                if (cmd.Op == "quit")
                                {
                                    return;
                                }
                            }
                            catch
                            {
                                // Ignore malformed NDJSON command lines.
                            }
                        }
                    }
                    catch
                    {
                        // Stdin error treated as EOF.
                    }
                    InboundCommand eofQuit = new InboundCommand();
                    eofQuit.Op = "quit";
                    window.EnqueueCommand(eofQuit);
                });
                reader.IsBackground = true;
                reader.Start();

                Application.Run();
            }
            return 0;
        }
    }
}
