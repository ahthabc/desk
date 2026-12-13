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
  @override
  void initState() {
    super.initState();
    _restore();
  }

  Future<void> _restore() async {
    try {
      await widget.account.restore();
    } on DeskError catch (e) {
      widget.account.warning = e.message;
    } finally {
      if (mounted) setState(() => _loading = false);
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
