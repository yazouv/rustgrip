FROM alpine:3.20
RUN apk add --no-cache openssl
COPY gen.sh /gen.sh
ENTRYPOINT ["sh", "/gen.sh", "/out"]
