bool zhidieHasTemporaryPassword(String verificationMethod, String approveMode) =>
    approveMode != 'click' && verificationMethod != 'use-permanent-password';

String zhidieAssistanceShareText({
  required String id,
  required String temporaryPassword,
  required String verificationMethod,
  required String approveMode,
}) {
  final password = zhidieHasTemporaryPassword(verificationMethod, approveMode)
      ? '\n临时密码：$temporaryPassword' : '';
  return '设备码：$id$password';
}
