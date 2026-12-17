import 'package:material_ui/material_ui.dart';

import 'bridge.dart';
import 'desk_app.dart';
import 'desk_session.dart';

void main() {
  WidgetsFlutterBinding.ensureInitialized();
  runApp(
    DeskApp(
      account: DeskSession(
        localDevice: LocalDevice(service: agentService, serviceMode: agentMode),
      ),
      createRemote: createRemote,
    ),
  );
}
