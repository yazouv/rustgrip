-- The client certificate test's user: no password, a certificate signed by the CA required.
CREATE USER 'rg_cert'@'%' REQUIRE X509;
GRANT ALL ON *.* TO 'rg_cert'@'%';
