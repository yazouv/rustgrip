FROM alpine:3.20
RUN apk add --no-cache openssh sqlite && ssh-keygen -A \
 && adduser -D -s /bin/sh rg && echo 'rg:rgpass' | chpasswd \
 && sed -i -e 's/^#\?PasswordAuthentication.*/PasswordAuthentication yes/' \
       -e 's/^AllowTcpForwarding no/AllowTcpForwarding yes/' /etc/ssh/sshd_config
CMD ["/usr/sbin/sshd", "-D", "-e"]
