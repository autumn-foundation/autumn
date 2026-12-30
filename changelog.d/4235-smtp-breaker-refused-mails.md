### Fixed

- **mail:** a mail that the SMTP server refuses no longer counts as an outage
  for the `smtp_mailer` circuit breaker (issue #4235). Before, ten mails to
  unknown addresses stopped all mail of the process for 60 seconds. A lost
  connection, a failed login and a `421` still open the breaker.
