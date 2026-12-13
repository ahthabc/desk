import 'dart:ui' show AppExitResponse;

import 'package:material_ui/material_ui.dart';

import 'desk_session.dart';
import 'design.dart';
import 'login.dart';
import 'remote.dart';
import 'workspace.dart';

class DeskApp extends StatefulWidget {
  const DeskApp({super.key, required this.account, required this.createRemote});
  final DeskSession account;
  final Remote Function() createRemote;
  @override
  State<DeskApp> createState() => _DeskAppState();
}

class _DeskAppState extends State<DeskApp> {
  bool _loading = true;
  late final AppLifecycleListener _lifecycle;
  @override
  void initState() {
    super.initState();
    _lifecycle = AppLifecycleListener(
      onDetach: () => widget.account.localDevice?.stop(),
      onExitRequested: () async {
        widget.account.localDevice?.stop();
        return AppExitResponse.exit;
      },
    );
    _restore();
  }

  @override
  void didUpdateWidget(DeskApp oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.account != widget.account) {
      oldWidget.account.localDevice?.stop();
      _loading = true;
      _restore();
    }
  }

  @override
  void dispose() {
    _lifecycle.dispose();
    widget.account.localDevice?.stop();
    super.dispose();
  }

  Future<void> _restore() async {
    final account = widget.account;
    try {
      await account.restore();
    } on DeskError catch (e) {
      account.warning = e.message;
    } finally {
      if (mounted && account == widget.account) {
        setState(() => _loading = false);
      } else {
        account.localDevice?.stop();
      }
    }
  }

  @override
  Widget build(BuildContext context) => MaterialApp(
    title: 'Desk',
    debugShowCheckedModeBanner: false,
    locale: const Locale('zh', 'CN'),
    supportedLocales: const [Locale('zh', 'CN')],
    localizationsDelegates: GlobalMaterialLocalizations.delegates,
    theme: deskTheme(),
    home: _loading
        ? const Scaffold(body: Center(child: CircularProgressIndicator()))
        : ListenableBuilder(
            listenable: widget.account,
            builder: (context, _) => widget.account.signedIn
                ? Workspace(
                    account: widget.account,
                    createRemote: widget.createRemote,
                  )
                : Login(account: widget.account),
          ),
  );
}
